// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pure validation, parsing, formatting, and state transitions for session monitors.
//!
//! Monitors belong to a Vapor session (`VAPOR_SESSION_ID`), persist in `vapord`,
//! and survive in-place login switches, cross-client harness switches, wrapper
//! upgrades, and daemon restarts.

use vapor_proto::MessageDeliveryMode;
use vapor_proto::monitors::{CreateMonitorRequest, MonitorPhase, MonitorRecord, MonitorTarget};
use vapor_proto::selection_effects::inbox_line_exact;

/// Inbox message source prefix for session monitor notifications.
pub const MESSAGE_SOURCE: &str = "monitor";

/// Shortest interval allowed between wakes or GitHub polls (30 seconds).
pub const MIN_INTERVAL_SECS: u64 = 30;
/// Longest interval allowed (7 days).
pub const MAX_INTERVAL_SECS: u64 = 7 * 24 * 60 * 60;
/// Default check count for a recurring timer monitor.
pub const DEFAULT_TIMER_MAX_CHECKS: u32 = 24;
/// Upper bound on checks for a recurring timer monitor.
pub const MAX_CHECKS_LIMIT: u32 = 200;
/// Default lifetime before an unfinished monitor expires (24 hours).
pub const DEFAULT_TTL_SECS: u64 = 24 * 60 * 60;
/// Maximum lifetime allowed (7 days).
pub const MAX_TTL_SECS: u64 = 7 * 24 * 60 * 60;
/// Default poll interval for a GitHub Actions workflow run monitor (60 seconds).
pub const DEFAULT_GITHUB_RUN_INTERVAL_SECS: u64 = 60;
/// Maximum active monitors owned by a single session at once.
pub const MAX_ACTIVE_PER_SESSION: usize = 16;
/// Maximum characters in a monitor label.
pub const MAX_LABEL_CHARS: usize = 64;
/// Maximum characters in a monitor prompt.
pub const MAX_PROMPT_CHARS: usize = 280;
/// Maximum characters in a completion note.
pub const MAX_NOTE_CHARS: usize = 200;
/// Maximum characters in an idempotency key.
pub const MAX_KEY_CHARS: usize = 64;
/// Maximum backoff between transient GitHub poll errors (5 minutes).
pub const MAX_POLL_BACKOFF_SECS: u64 = 300;
/// Grace period before closing a monitor whose session has not yet re-adopted after a restart.
pub const SESSION_MISSING_GRACE_SECS: u64 = 120;
/// Upper-bound sample ID matching `mon-{u64_hex}-{8_hex}` (29 chars).
const MAX_ID_SAMPLE: &str = "mon-ffffffffffffffff-ffffffff";

pub use vapor_proto::monitors::MonitorRegistration as ValidatedCreate;

/// One poll observation for a GitHub Actions workflow run monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubRunObservation {
    Poll {
        status: String,
        conclusion: Option<String>,
    },
    Error(String),
}

/// Side effect returned by a pure monitor step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorEffect {
    QueueWake { message_id: String, text: String },
}

/// Formats `n` with singular/plural agreement (`1 check`, `2 checks`).
#[must_use]
pub fn format_checks(n: u32) -> String {
    if n == 1 {
        "1 check".to_owned()
    } else {
        format!("{n} checks")
    }
}

/// Parses a positive duration string composed of integer segments with `s`, `m`, `h`, or `d`
/// suffixes, such as `30s`, `10m`, `2h`, `1d`, or `1h30m`.
pub fn parse_duration_secs(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("duration must not be empty (examples: 30s, 10m, 2h, 1d)".to_owned());
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut total: u64 = 0;
    let mut segments = 0u32;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return Err(format!(
                "invalid duration `{raw}` (use positive numbers with s, m, h, or d, such as 10m or 1h30m)"
            ));
        }
        let amount: u64 = trimmed[start..i]
            .parse()
            .map_err(|_| format!("duration `{raw}` is too large"))?;
        let unit_secs: u64 = match bytes[i].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            b'd' => 86_400,
            _ => {
                return Err(format!(
                    "invalid duration unit in `{raw}` (use s, m, h, or d)"
                ));
            }
        };
        i += 1;
        let part = amount
            .checked_mul(unit_secs)
            .ok_or_else(|| format!("duration `{raw}` overflows"))?;
        total = total
            .checked_add(part)
            .ok_or_else(|| format!("duration `{raw}` overflows"))?;
        segments += 1;
        if segments > 4 {
            return Err(format!("duration `{raw}` has too many parts"));
        }
    }
    if total == 0 {
        return Err("duration must be greater than zero".to_owned());
    }
    Ok(total)
}

/// Formats `secs` into a compact human-readable duration such as `30s`, `10m`, or `1h30m`.
#[must_use]
pub fn format_duration_secs(secs: u64) -> String {
    if secs == 0 {
        return "0s".to_owned();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    let mut out = String::new();
    if days > 0 {
        out.push_str(&format!("{days}d"));
    }
    if hours > 0 {
        out.push_str(&format!("{hours}h"));
    }
    if mins > 0 {
        out.push_str(&format!("{mins}m"));
    }
    if rem > 0 {
        out.push_str(&format!("{rem}s"));
    }
    out
}

/// Validates a caller-supplied idempotency key: 1..=64 ASCII `[A-Za-z0-9._:-]`.
#[must_use]
pub fn valid_monitor_key(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_KEY_CHARS
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

/// Validates a monitor identifier: 1..=64 ASCII `[A-Za-z0-9._-]`.
#[must_use]
pub fn valid_monitor_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn normalize_github_host(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower.strip_suffix(":443").unwrap_or(&lower);
    if stripped.is_empty() || stripped == "github.com" {
        String::new()
    } else {
        stripped.to_owned()
    }
}

fn github_target(
    host: &str,
    repo: &str,
    run_id: u64,
    attempt: Option<u32>,
) -> Result<MonitorTarget, String> {
    if !host.is_empty() && !crate::forge::valid_forge_host(host) {
        return Err(format!("invalid GitHub host `{host}`"));
    }
    if !crate::landing::valid_repo(repo) {
        return Err(format!("invalid GitHub repository `{repo}`"));
    }
    if run_id == 0 {
        return Err("GitHub run ID must be greater than zero".to_owned());
    }
    let host = normalize_github_host(host);
    let display_host = if host.is_empty() { "github.com" } else { &host };
    let repo = repo.to_ascii_lowercase();
    let url = format!("https://{display_host}/{repo}/actions/runs/{run_id}");
    match attempt {
        None => Ok(MonitorTarget::GithubRun {
            host,
            repo,
            run_id,
            url,
        }),
        Some(0) => Err("Choose a positive GitHub attempt number.".into()),
        Some(attempt) => Ok(MonitorTarget::GithubAttempt {
            host,
            repo,
            run_id,
            attempt,
            url: format!("{url}/attempts/{attempt}"),
        }),
    }
}

fn attempt_number(raw: &str) -> Result<u32, String> {
    raw.parse::<u32>()
        .ok()
        .filter(|n| *n > 0 && raw.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| "Choose a positive GitHub attempt number.".into())
}

/// Parses a GitHub Actions workflow run target:
/// - `https://github.com/<owner>/<repo>/actions/runs/<run_id>` (or a validated GitHub Enterprise host)
/// - `<owner>/<repo>#<run_id>` (defaults to `github.com`)
/// - Add `/attempts/2` to a run URL or `@2` to a short target to pin an attempt.
pub fn parse_github_run_target(raw: &str) -> Result<MonitorTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("GitHub run target must be a run URL or owner/repo#run_id".to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let (without_frag, _) = rest.split_once('#').unwrap_or((rest, ""));
        let (without_query, _) = without_frag.split_once('?').unwrap_or((without_frag, ""));
        let mut parts = without_query.trim_end_matches('/').split('/');
        let host = parts.next().unwrap_or("");
        let owner = parts.next().unwrap_or("");
        let repo_name = parts.next().unwrap_or("");
        let actions = parts.next().unwrap_or("");
        let runs = parts.next().unwrap_or("");
        let run_str = parts.next().unwrap_or("");
        // Allow optional `/attempts/<n>` or `/job/<n>` suffix, reject anything malformed.
        let mut attempt = None;
        if let Some(next) = parts.next() {
            let extra = parts.next().unwrap_or("");
            if !matches!(next, "attempts" | "job" | "jobs")
                || extra.is_empty()
                || !extra.bytes().all(|b| b.is_ascii_digit())
                || parts.next().is_some()
            {
                return Err(format!("invalid GitHub Actions run URL `{raw}`"));
            }
            if next == "attempts" {
                attempt = Some(attempt_number(extra)?);
            }
        }
        if !crate::forge::valid_forge_host(host)
            || actions != "actions"
            || runs != "runs"
            || run_str.is_empty()
            || !run_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!(
                "invalid GitHub Actions run URL `{raw}` (expected https://github.com/<owner>/<repo>/actions/runs/<id>)"
            ));
        }
        let repo = format!("{owner}/{repo_name}");
        let run_id = run_str
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("invalid GitHub run ID `{run_str}`"))?;
        return github_target(host, &repo, run_id, attempt);
    }

    if let Some((repo_raw, id_raw)) = trimmed.split_once('#') {
        let (id_raw, attempt) = match id_raw.split_once('@') {
            Some((id, attempt)) => (id, Some(attempt_number(attempt)?)),
            None => (id_raw, None),
        };
        if id_raw.is_empty() || !id_raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid GitHub run ID `{id_raw}`"));
        }
        let run_id = id_raw
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("invalid GitHub run ID `{id_raw}`"))?;
        return github_target("", repo_raw, run_id, attempt);
    }

    Err(format!(
        "invalid GitHub run target `{raw}` (use https://github.com/<owner>/<repo>/actions/runs/<id> or owner/repo#<id>)"
    ))
}

/// Sanitizes external status, conclusion, or error text into a single safe line
/// free of every character rejected by [`crate::typed_input::typed_line`].
#[must_use]
pub fn sanitize_token(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut written = 0usize;
    let mut prev_space = true;
    for ch in raw.chars() {
        let forbidden = ch.is_control()
            || crate::typed_input::refusal(ch).is_some()
            || matches!(
                ch,
                '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
            );
        if forbidden || ch.is_whitespace() {
            if !prev_space && written < max_chars {
                out.push(' ');
                written += 1;
                prev_space = true;
            }
            continue;
        }
        if written >= max_chars {
            break;
        }
        out.push(ch);
        written += 1;
        prev_space = false;
    }
    out.trim().to_owned()
}

/// Validates single-line monitor text against terminal control/layout hazards and length.
pub fn validate_text(raw: &str, field: &str, max_chars: usize) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    let line = crate::typed_input::typed_line(raw, false)
        .map_err(|err| format!("{field} rejected: {}", err.reason()))?;
    let count = line.chars().count();
    if count > max_chars {
        return Err(format!(
            "{field} is {count} characters, exceeding the {max_chars}-character limit"
        ));
    }
    Ok(line)
}

/// Validates and canonicalizes a `CreateMonitorRequest`.
pub fn validate_create_request(req: &CreateMonitorRequest) -> Result<ValidatedCreate, String> {
    if req.interval_secs < MIN_INTERVAL_SECS || req.interval_secs > MAX_INTERVAL_SECS {
        return Err(format!(
            "interval must be between {} and {}",
            format_duration_secs(MIN_INTERVAL_SECS),
            format_duration_secs(MAX_INTERVAL_SECS)
        ));
    }
    let target = match &req.target {
        MonitorTarget::Timer => MonitorTarget::Timer,
        MonitorTarget::GithubRun {
            host,
            repo,
            run_id,
            url,
        }
        | MonitorTarget::GithubAttempt {
            host,
            repo,
            run_id,
            url,
            ..
        } => {
            let attempt = req.target.attempt();
            let canonical = github_target(host, repo, *run_id, attempt)?;
            if !url.is_empty()
                && (attempt.is_some() || url.contains("/attempts/"))
                && parse_github_run_target(url)? != canonical
            {
                return Err("The GitHub attempt must match the run URL.".into());
            }
            canonical
        }
    };

    let max_checks = match &target {
        MonitorTarget::Timer => {
            let checks = req.max_checks.unwrap_or(DEFAULT_TIMER_MAX_CHECKS);
            if checks == 0 || checks > MAX_CHECKS_LIMIT {
                return Err(format!(
                    "max_checks must be between 1 and {MAX_CHECKS_LIMIT}"
                ));
            }
            checks
        }
        MonitorTarget::GithubRun { .. } | MonitorTarget::GithubAttempt { .. } => 1,
    };

    let default_ttl = match &target {
        MonitorTarget::Timer if max_checks == 1 => req
            .interval_secs
            .saturating_add(3600)
            .clamp(DEFAULT_TTL_SECS, MAX_TTL_SECS),
        _ => req
            .interval_secs
            .saturating_mul(2)
            .clamp(DEFAULT_TTL_SECS, MAX_TTL_SECS),
    };
    let ttl_secs = req.ttl_secs.unwrap_or(default_ttl);
    if matches!(target, MonitorTarget::Timer) && max_checks > 1 && ttl_secs <= req.interval_secs {
        return Err(
            "ttl must be longer than the check interval for recurring monitors (use --in for a single wake)"
                .to_owned(),
        );
    }
    if ttl_secs < req.interval_secs {
        return Err("ttl must be at least as long as the check interval".to_owned());
    }
    if ttl_secs > MAX_TTL_SECS {
        return Err(format!(
            "ttl must not exceed {}",
            format_duration_secs(MAX_TTL_SECS)
        ));
    }

    let label = validate_text(&req.label, "label", MAX_LABEL_CHARS)?;
    let prompt = validate_text(&req.prompt, "prompt", MAX_PROMPT_CHARS)?;
    if matches!(target, MonitorTarget::Timer) && prompt.is_empty() {
        return Err("timer monitors require a prompt describing what to check".to_owned());
    }

    let key = match req.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => {
            if !valid_monitor_key(k) {
                return Err(format!(
                    "key must be 1 to {MAX_KEY_CHARS} ASCII [A-Za-z0-9._:-] characters"
                ));
            }
            Some(k.to_owned())
        }
        None => None,
    };

    // Ensure every worst-case wake line (non-final, final, completion, and expiry) fits
    // the main-turn inline inbox budget before storing the monitor.
    let limit = crate::messaging::max_inbox_text_chars(MessageDeliveryMode::MainTurn);
    let mut worst_lines = vec![expired_line(MAX_ID_SAMPLE, &label, &"x".repeat(180))];
    match &target {
        MonitorTarget::Timer => {
            worst_lines.push(timer_wake_line(
                MAX_ID_SAMPLE,
                &label,
                max_checks,
                max_checks,
                &prompt,
            ));
            if max_checks > 1 {
                worst_lines.push(timer_wake_line(
                    MAX_ID_SAMPLE,
                    &label,
                    max_checks - 1,
                    max_checks,
                    &prompt,
                ));
            }
        }
        MonitorTarget::GithubRun { .. } | MonitorTarget::GithubAttempt { .. } => {
            worst_lines.push(completed_line(
                MAX_ID_SAMPLE,
                &label,
                &inbox_run(&target).unwrap_or_default(),
                &"x".repeat(32),
                &prompt,
            ));
        }
    }
    for line in &worst_lines {
        if inbox_line_exact(line, limit).is_err() {
            return Err(format!(
                "monitor label and prompt exceed the {limit}-character session message limit; shorten them"
            ));
        }
    }

    Ok(ValidatedCreate {
        target,
        interval_secs: req.interval_secs,
        max_checks,
        ttl_secs,
        label,
        prompt,
        key,
    })
}

/// Formats the one-line inbox prompt for a timer monitor check.
#[must_use]
pub fn timer_wake_line(
    id: &str,
    label: &str,
    check_num: u32,
    max_checks: u32,
    prompt: &str,
) -> String {
    let final_check = check_num >= max_checks;
    let check_part = if max_checks == 1 {
        "scheduled check".to_owned()
    } else if final_check {
        format!("final check {check_num}/{max_checks}")
    } else {
        format!("check {check_num}/{max_checks}")
    };
    let header = if label.is_empty() {
        format!("Monitor {id} ({check_part}):")
    } else {
        format!("Monitor {id} ({label}, {check_part}):")
    };
    if final_check {
        format!("{header} {prompt}")
    } else {
        format!("{header} {prompt} Run `vapor monitor done {id}` when finished.")
    }
}

/// Formats the one-line inbox prompt when a watched GitHub Actions run completes.
#[must_use]
pub fn github_run_completed_line(
    id: &str,
    label: &str,
    repo: &str,
    run_id: u64,
    conclusion: &str,
    prompt: &str,
) -> String {
    completed_line(id, label, &format!("{repo}#{run_id}"), conclusion, prompt)
}

// The inbox removes '@' and an expiry can trim long repository names.
// Use the same identity for completion, both expiry paths, and preflight.
fn inbox_run(target: &MonitorTarget) -> Option<String> {
    match target {
        MonitorTarget::GithubAttempt {
            run_id,
            attempt,
            repo,
            ..
        } => Some(format!("#{run_id} attempt {attempt} in {repo}")),
        _ => target.github_label(),
    }
}

fn completed_line(id: &str, label: &str, run: &str, conclusion: &str, prompt: &str) -> String {
    let concl = sanitize_token(conclusion, 32);
    let concl = if concl.is_empty() {
        "completed".to_owned()
    } else {
        concl
    };
    let header = if label.is_empty() {
        format!("Monitor {id}:")
    } else {
        format!("Monitor {id} ({label}):")
    };
    if prompt.is_empty() {
        format!("{header} GitHub run {run} completed ({concl}).")
    } else {
        format!("{header} GitHub run {run} completed ({concl}). {prompt}")
    }
}

/// Formats the one-line inbox prompt when a monitor expires before completion.
#[must_use]
pub fn expired_line(id: &str, label: &str, detail: &str) -> String {
    let clean_detail = sanitize_token(detail, 180);
    let header = if label.is_empty() {
        format!("Monitor {id}")
    } else {
        format!("Monitor {id} ({label})")
    };
    if clean_detail.is_empty() {
        format!("{header} expired.")
    } else {
        format!("{header} expired: {clean_detail}.")
    }
}

/// Pure reducer step for a timer monitor when `now >= next_check_at`.
///
/// If a previous wake message for this monitor is still waiting (`queued` or `claimed`)
/// in `session_inbox`, no duplicate message is queued and `checks_fired` is preserved.
pub fn step_timer(
    record: &mut MonitorRecord,
    now: u64,
    pending_inbox_waiting: bool,
) -> Vec<MonitorEffect> {
    if record.phase.is_terminal() {
        return Vec::new();
    }
    if pending_inbox_waiting {
        record.updated_at_secs = now;
        if now >= record.expires_at_secs {
            record.phase = MonitorPhase::Expired;
            record.next_check_at_secs = None;
            record.detail = Some("expired while earlier wake was still pending".to_owned());
        } else {
            let recheck = now.saturating_add(record.interval_secs.min(60));
            record.next_check_at_secs = Some(recheck.min(record.expires_at_secs));
        }
        return Vec::new();
    }

    record.pending_message_id = None;
    if now > record.expires_at_secs || (now == record.expires_at_secs && record.checks_fired > 0) {
        record.phase = MonitorPhase::Expired;
        record.next_check_at_secs = None;
        record.updated_at_secs = now;
        let detail = if record.checks_fired == 0 {
            "reached expiry before first check".to_owned()
        } else {
            format!(
                "reached expiry after {} of {}",
                record.checks_fired,
                format_checks(record.max_checks)
            )
        };
        record.detail = Some(detail.clone());
        let message_id = format!("{MESSAGE_SOURCE}/{}/expired", record.id);
        record.pending_message_id = Some(message_id.clone());
        let text = expired_line(&record.id, &record.label, &detail);
        return vec![MonitorEffect::QueueWake { message_id, text }];
    }

    record.checks_fired = record.checks_fired.saturating_add(1);
    record.last_checked_at_secs = Some(now);
    record.updated_at_secs = now;
    let message_id = format!("{MESSAGE_SOURCE}/{}/{}", record.id, record.checks_fired);
    record.pending_message_id = Some(message_id.clone());
    // Complete immediately if this is the final check or the monitor reaches expiry at `now`.
    let finishes_now = record.checks_fired >= record.max_checks || now >= record.expires_at_secs;
    let effective_max = if finishes_now && record.checks_fired < record.max_checks {
        record.checks_fired
    } else {
        record.max_checks
    };
    let text = timer_wake_line(
        &record.id,
        &record.label,
        record.checks_fired,
        effective_max,
        &record.prompt,
    );
    if finishes_now {
        record.phase = MonitorPhase::Completed;
        record.next_check_at_secs = None;
        record.detail = Some(format!(
            "queued {} of {}",
            record.checks_fired,
            format_checks(record.max_checks)
        ));
    } else {
        let next = now.saturating_add(record.interval_secs);
        record.next_check_at_secs = Some(next.min(record.expires_at_secs));
    }
    vec![MonitorEffect::QueueWake { message_id, text }]
}

/// Pure reducer step for a GitHub Actions workflow run monitor.
pub fn step_github_run(
    record: &mut MonitorRecord,
    now: u64,
    obs: GithubRunObservation,
) -> Vec<MonitorEffect> {
    if record.phase.is_terminal() {
        return Vec::new();
    }
    let Some(run) = inbox_run(&record.target) else {
        return Vec::new();
    };

    record.last_checked_at_secs = Some(now);
    record.updated_at_secs = now;

    match obs {
        GithubRunObservation::Poll { status, conclusion } => {
            let status = sanitize_token(&status, 32).to_ascii_lowercase();
            let conclusion = conclusion
                .map(|c| sanitize_token(&c, 32).to_ascii_lowercase())
                .filter(|c| !c.is_empty());
            record.consecutive_errors = 0;
            record.last_error = None;
            record.last_status = (!status.is_empty()).then_some(status.clone());
            record.last_conclusion = conclusion.clone();

            if status == "completed" {
                let concl = conclusion.as_deref().unwrap_or("completed");
                record.phase = MonitorPhase::Completed;
                record.next_check_at_secs = None;
                record.checks_fired = record.checks_fired.saturating_add(1);
                record.detail = Some(format!("completed ({concl})"));
                let message_id = format!("{MESSAGE_SOURCE}/{}/completed", record.id);
                record.pending_message_id = Some(message_id.clone());
                let text = completed_line(&record.id, &record.label, &run, concl, &record.prompt);
                return vec![MonitorEffect::QueueWake { message_id, text }];
            }

            if now >= record.expires_at_secs {
                record.phase = MonitorPhase::Expired;
                record.next_check_at_secs = None;
                let state = if status.is_empty() {
                    "unfinished"
                } else {
                    status.as_str()
                };
                let detail = format!("GitHub run {run} still {state}");
                record.detail = Some(detail.clone());
                let message_id = format!("{MESSAGE_SOURCE}/{}/expired", record.id);
                record.pending_message_id = Some(message_id.clone());
                let text = expired_line(&record.id, &record.label, &detail);
                return vec![MonitorEffect::QueueWake { message_id, text }];
            }

            let next = now.saturating_add(record.interval_secs);
            record.next_check_at_secs = Some(next.min(record.expires_at_secs));
            Vec::new()
        }
        GithubRunObservation::Error(err) => {
            record.consecutive_errors = record.consecutive_errors.saturating_add(1);
            let clean_err = sanitize_token(&err, 180);
            record.last_error = (!clean_err.is_empty()).then_some(clean_err.clone());

            if now >= record.expires_at_secs {
                record.phase = MonitorPhase::Expired;
                record.next_check_at_secs = None;
                let detail = if clean_err.is_empty() {
                    format!("could not read GitHub run {run}")
                } else {
                    format!("GitHub run {run} unreadable: {clean_err}")
                };
                record.detail = Some(detail.clone());
                let message_id = format!("{MESSAGE_SOURCE}/{}/expired", record.id);
                record.pending_message_id = Some(message_id.clone());
                let text = expired_line(&record.id, &record.label, &detail);
                return vec![MonitorEffect::QueueWake { message_id, text }];
            }

            let shift = record.consecutive_errors.saturating_sub(1).min(4);
            let factor = 1u64 << shift;
            let cap = record.interval_secs.max(MAX_POLL_BACKOFF_SECS);
            let delay = record.interval_secs.saturating_mul(factor).min(cap);
            record.next_check_at_secs = Some(now.saturating_add(delay).min(record.expires_at_secs));
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample_timer(max_checks: u32, interval_secs: u64, expires_at_secs: u64) -> MonitorRecord {
        MonitorRecord {
            id: "mon-1".into(),
            session_id: "vapor-1-100".into(),
            target: MonitorTarget::Timer,
            phase: MonitorPhase::Active,
            label: "Release review".into(),
            prompt: "Check release status.".into(),
            key: None,
            interval_secs,
            checks_fired: 0,
            max_checks,
            created_at_secs: 100,
            updated_at_secs: 100,
            next_check_at_secs: Some(100 + interval_secs),
            expires_at_secs,
            last_checked_at_secs: None,
            last_status: None,
            last_conclusion: None,
            last_error: None,
            consecutive_errors: 0,
            pending_message_id: None,
            detail: None,
        }
    }

    fn sample_github_run(interval_secs: u64, expires_at_secs: u64) -> MonitorRecord {
        MonitorRecord {
            id: "mon-gh1".into(),
            session_id: "vapor-1-100".into(),
            target: MonitorTarget::GithubRun {
                host: String::new(),
                repo: "vaportown/vapor-mac".into(),
                run_id: 52_010_677_056,
                url: "https://github.com/vaportown/vapor-mac/actions/runs/52010677056".into(),
            },
            phase: MonitorPhase::Active,
            label: "Release build".into(),
            prompt: "Verify published release.".into(),
            key: None,
            interval_secs,
            checks_fired: 0,
            max_checks: 1,
            created_at_secs: 100,
            updated_at_secs: 100,
            next_check_at_secs: Some(100),
            expires_at_secs,
            last_checked_at_secs: None,
            last_status: None,
            last_conclusion: None,
            last_error: None,
            consecutive_errors: 0,
            pending_message_id: None,
            detail: None,
        }
    }

    #[test]
    fn duration_parser_and_formatter_cover_valid_and_invalid_inputs() {
        assert_eq!(parse_duration_secs("30s").unwrap(), 30);
        assert_eq!(parse_duration_secs("10m").unwrap(), 600);
        assert_eq!(parse_duration_secs("2h").unwrap(), 7200);
        assert_eq!(parse_duration_secs("1d").unwrap(), 86_400);
        assert_eq!(parse_duration_secs("1h30m").unwrap(), 5400);
        assert_eq!(parse_duration_secs("2m15s").unwrap(), 135);
        assert_eq!(format_duration_secs(5400), "1h30m");
        assert_eq!(format_duration_secs(86_430), "1d30s");

        for bad in ["", "0s", "10", "-5m", "5w", "abc", "1d2h3m4s5s", "10m 5s"] {
            assert!(parse_duration_secs(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn github_run_target_parses_urls_strips_443_and_rejects_bad_input() {
        assert_eq!(
            parse_github_run_target(
                "https://github.com:443/Vaportown/Vapor-Mac/actions/runs/52010677056"
            )
            .unwrap(),
            MonitorTarget::GithubRun {
                host: String::new(),
                repo: "vaportown/vapor-mac".into(),
                run_id: 52_010_677_056,
                url: "https://github.com/vaportown/vapor-mac/actions/runs/52010677056".into(),
            }
        );
        assert_eq!(
            parse_github_run_target(
                "https://ghe.example.com:443/team/app/actions/runs/42/attempts/2?check=1"
            )
            .unwrap(),
            MonitorTarget::GithubAttempt {
                host: "ghe.example.com".into(),
                repo: "team/app".into(),
                run_id: 42,
                attempt: 2,
                url: "https://ghe.example.com/team/app/actions/runs/42/attempts/2".into(),
            }
        );
        assert_eq!(
            parse_github_run_target("vaportown/vapor#99").unwrap(),
            MonitorTarget::GithubRun {
                host: String::new(),
                repo: "vaportown/vapor".into(),
                run_id: 99,
                url: "https://github.com/vaportown/vapor/actions/runs/99".into(),
            }
        );
        for bad in [
            "",
            "http://github.com/a/b/actions/runs/1",
            "https://github.com/a/b/pull/1",
            "https://github.com/a/b/actions/runs/0",
            "https://github.com/a/b/actions/runs/abc",
            "vaportown/vapor#0",
            "a/b#7@0",
            "a/b#7@+2",
            "a/b#7@2@3",
            "a/b#7@4294967296",
            "https://github.com/a/b/actions/runs/7/attempts/0",
            "https://github.com/a/b/actions/runs/7/attempts/2/other",
            "not-a-run",
        ] {
            assert!(parse_github_run_target(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_attempt_stays_in_the_target_and_wake_message() {
        let mut record = sample_github_run(60, 10_000);
        record.target = parse_github_run_target("Example/Project#42@2").unwrap();
        assert_eq!(
            record.target,
            parse_github_run_target(
                "https://github.com/example/project/actions/runs/42/attempts/2"
            )
            .unwrap()
        );
        let done = step_github_run(
            &mut record,
            10,
            GithubRunObservation::Poll {
                status: "completed".into(),
                conclusion: Some("failure".into()),
            },
        );
        let [MonitorEffect::QueueWake { text, .. }] = done.as_slice() else {
            panic!("expected one wake for the pinned attempt");
        };
        let limit = crate::messaging::max_inbox_text_chars(MessageDeliveryMode::MainTurn);
        let delivered = inbox_line_exact(text, limit).unwrap();
        assert!(delivered.contains("#42 attempt 2 in example/project completed (failure)"));
        assert_eq!(
            record.target.github_label().as_deref(),
            Some("example/project#42@2")
        );
        assert!(
            crate::missions::wake::target("example/project#42@2")
                .unwrap_err()
                .contains("--wait")
        );
    }

    #[test]
    fn an_expired_attempt_never_looks_like_a_different_run() {
        for observation in [
            GithubRunObservation::Poll {
                status: "in_progress".into(),
                conclusion: None,
            },
            GithubRunObservation::Error("Unavailable".into()),
            GithubRunObservation::Error(String::new()),
        ] {
            for repo in [
                "example/project".to_string(),
                format!("{}/{}", "x".repeat(39), "y".repeat(100)),
            ] {
                let mut record = sample_github_run(60, 160);
                record.target = parse_github_run_target(&format!("{repo}#42@2")).unwrap();
                let result = step_github_run(&mut record, 160, observation.clone());
                let [MonitorEffect::QueueWake { text, .. }] = result.as_slice() else {
                    panic!("missing expiry")
                };
                let line = inbox_line_exact(
                    text,
                    crate::messaging::max_inbox_text_chars(MessageDeliveryMode::MainTurn),
                )
                .unwrap();
                assert!(line.contains("expired"));
                assert!(line.contains("#42 attempt 2"));
                assert!(!line.contains("#422"));
                assert_eq!(record.target.github_label(), Some(format!("{repo}#42@2")));
            }
        }
    }

    #[test]
    fn reject_a_pin_that_disagrees_with_the_request_or_names_a_different_run() {
        let mut request = CreateMonitorRequest {
            target: parse_github_run_target("org/tool#7@2").unwrap(),
            interval_secs: 60,
            max_checks: None,
            ttl_secs: None,
            label: String::new(),
            prompt: String::new(),
            key: None,
            session_id: None,
        };
        assert!(validate_create_request(&request).is_ok());
        for url in [
            "https://github.com/org/tool/actions/runs/77/attempts/2",
            "https://github.com/org/tool/actions/runs/7/attempts/3",
            "https://github.com/org/tool/actions/runs/7",
        ] {
            if let MonitorTarget::GithubAttempt { url: actual, .. } = &mut request.target {
                *actual = url.to_owned();
            }
            assert!(validate_create_request(&request).is_err());
        }
        request.target = MonitorTarget::GithubRun {
            host: String::new(),
            repo: "org/tool".into(),
            run_id: 7,
            url: "https://github.com/org/tool/actions/runs/7/attempts/2".into(),
        };
        assert!(validate_create_request(&request).is_err());
    }

    #[test]
    fn timer_coalesces_while_previous_wake_is_pending_and_completes_on_max_checks() {
        let mut mon = sample_timer(2, 600, 10_000);
        let first = step_timer(&mut mon, 700, false);
        assert_eq!(first.len(), 1);
        assert_eq!(mon.checks_fired, 1);
        assert_eq!(mon.phase, MonitorPhase::Active);
        assert_eq!(mon.pending_message_id.as_deref(), Some("monitor/mon-1/1"));
        assert_eq!(mon.next_check_at_secs, Some(1300));

        // While the first wake is still waiting in inbox, do not spam or consume check 2.
        let deferred = step_timer(&mut mon, 1300, true);
        assert!(deferred.is_empty());
        assert_eq!(mon.checks_fired, 1);
        assert_eq!(mon.phase, MonitorPhase::Active);
        assert_eq!(mon.next_check_at_secs, Some(1360));

        // Once settled, check 2 fires and completes the monitor.
        let second = step_timer(&mut mon, 1360, false);
        assert_eq!(second.len(), 1);
        assert_eq!(mon.checks_fired, 2);
        assert_eq!(mon.phase, MonitorPhase::Completed);
        assert_eq!(mon.next_check_at_secs, None);
        // Completing the timer queues the wake. The client can still be at a question.
        assert_eq!(mon.detail.as_deref(), Some("queued 2 of 2 checks"));
        assert_eq!(mon.pending_message_id.as_deref(), Some("monitor/mon-1/2"));
        let MonitorEffect::QueueWake { text, .. } = &second[0];
        assert!(text.contains("final check 2/2"), "{text}");
        assert!(!text.contains("vapor monitor done"), "{text}");

        // Terminal monitor produces no further effects.
        assert!(step_timer(&mut mon, 2000, false).is_empty());
    }

    #[test]
    fn timer_expires_past_deadline_and_never_schedules_past_next_check_at_expiry() {
        // Past expiry with zero checks fired (e.g., machine asleep overnight): expires immediately.
        let mut late = sample_timer(1, 600, 1000);
        let eff = step_timer(&mut late, 5000, false);
        assert_eq!(eff.len(), 1);
        assert_eq!(late.phase, MonitorPhase::Expired);
        assert_eq!(late.checks_fired, 0);
        assert_eq!(late.next_check_at_secs, None);
        let MonitorEffect::QueueWake { text, .. } = &eff[0];
        assert!(text.contains("reached expiry before first check"), "{text}");

        // Evaluated exactly at expiry with zero checks fired: fires once and completes cleanly.
        let mut at_edge = sample_timer(3, 600, 700);
        let eff = step_timer(&mut at_edge, 700, false);
        assert_eq!(eff.len(), 1);
        assert_eq!(at_edge.phase, MonitorPhase::Completed);
        assert_eq!(at_edge.checks_fired, 1);
        assert_eq!(at_edge.next_check_at_secs, None);
        let MonitorEffect::QueueWake { text, .. } = &eff[0];
        assert!(!text.contains("vapor monitor done"), "{text}");
    }

    #[test]
    fn github_run_stays_silent_while_running_backs_off_on_errors_and_wakes_on_completion() {
        let mut mon = sample_github_run(60, 10_000);
        assert!(
            step_github_run(
                &mut mon,
                100,
                GithubRunObservation::Poll {
                    status: "in_progress".into(),
                    conclusion: None,
                },
            )
            .is_empty()
        );
        assert_eq!(mon.phase, MonitorPhase::Active);
        assert_eq!(mon.checks_fired, 0);
        assert_eq!(mon.next_check_at_secs, Some(160));

        assert!(
            step_github_run(
                &mut mon,
                160,
                GithubRunObservation::Error("gh timed out".into())
            )
            .is_empty()
        );
        assert_eq!(mon.consecutive_errors, 1);
        assert_eq!(mon.next_check_at_secs, Some(220));
        assert!(
            step_github_run(
                &mut mon,
                220,
                GithubRunObservation::Error("gh timed out".into())
            )
            .is_empty()
        );
        assert_eq!(mon.consecutive_errors, 2);
        assert_eq!(mon.next_check_at_secs, Some(340));

        let done = step_github_run(
            &mut mon,
            340,
            GithubRunObservation::Poll {
                status: "completed".into(),
                conclusion: Some("success".into()),
            },
        );
        assert_eq!(done.len(), 1);
        assert_eq!(mon.phase, MonitorPhase::Completed);
        assert_eq!(mon.consecutive_errors, 0);
        assert_eq!(mon.last_error, None);
        assert_eq!(mon.last_conclusion.as_deref(), Some("success"));
        assert_eq!(mon.next_check_at_secs, None);
        let MonitorEffect::QueueWake { message_id, text } = &done[0];
        assert_eq!(message_id, "monitor/mon-gh1/completed");
        assert!(text.contains("vaportown/vapor-mac#52010677056 completed (success)"));
        assert!(!crate::messaging::is_notice(&format!(
            "{}{text}",
            vapor_proto::selection_effects::PREFIX
        )));
    }

    #[test]
    fn validation_enforces_true_worst_case_inbox_length_and_recurring_ttl() {
        let mut req = CreateMonitorRequest {
            target: MonitorTarget::Timer,
            interval_secs: 60,
            max_checks: Some(5),
            ttl_secs: None,
            label: "Release".into(),
            prompt: "Check build.".into(),
            key: Some("rel-1".into()),
            session_id: None,
        };
        assert!(validate_create_request(&req).is_ok());

        // Recurring monitor with ttl == interval is rejected.
        req.ttl_secs = Some(60);
        assert!(validate_create_request(&req).is_err());
        req.ttl_secs = None;

        // Control chars and bad intervals rejected.
        req.prompt = "bad\x1b[31mseq".into();
        assert!(validate_create_request(&req).is_err());

        req.prompt = "Check build.".into();
        req.interval_secs = 5;
        assert!(validate_create_request(&req).is_err());

        req.interval_secs = 60;
        req.key = Some("bad key with spaces".into());
        assert!(validate_create_request(&req).is_err());

        // Long GitHub repo + label + prompt that would overflow with a 32-char conclusion is rejected.
        let long_repo = format!("{}/{}", "a".repeat(30), "b".repeat(50));
        let overflow_gh = CreateMonitorRequest {
            target: MonitorTarget::GithubRun {
                host: String::new(),
                repo: long_repo.clone(),
                run_id: 99_999_999_999,
                url: format!("https://github.com/{long_repo}/actions/runs/99999999999"),
            },
            interval_secs: 60,
            max_checks: Some(1),
            ttl_secs: None,
            label: "L".repeat(MAX_LABEL_CHARS),
            prompt: "P".repeat(MAX_PROMPT_CHARS),
            key: None,
            session_id: None,
        };
        assert!(validate_create_request(&overflow_gh).is_err());
    }

    #[test]
    fn sanitize_token_strips_all_typed_input_refusal_codepoints() {
        let hazardous =
            "ok\u{206A}\u{206F}\u{FFF9}\u{FFFB}\u{E0001}\u{E007F}\u{202E}\u{061C}\u{FEFF}end";
        let clean = sanitize_token(hazardous, 64);
        assert_eq!(clean, "ok end");
        assert!(crate::typed_input::typed_line(&clean, false).is_ok());
    }

    proptest! {
        #[test]
        fn attempts_round_trip_across_short_and_url_forms(id in 1u64..=u64::MAX,attempt in 1u32..=u32::MAX) {
            let short=parse_github_run_target(&format!("Example/Project#{id}@{attempt}")).unwrap();
            let url=parse_github_run_target(&format!("https://github.com/example/project/actions/runs/{id}/attempts/{attempt}")).unwrap();
            prop_assert_eq!(short.attempt(),Some(attempt));
            prop_assert_eq!(short,url);
        }

        #[test]
        fn duration_format_round_trips(secs in 1u64..=MAX_TTL_SECS) {
            let formatted = format_duration_secs(secs);
            prop_assert_eq!(parse_duration_secs(&formatted), Ok(secs));
        }

        #[test]
        fn arbitrary_external_text_always_produces_valid_inline_monitor_lines(raw in ".*") {
            let _ = parse_duration_secs(&raw);
            let _ = parse_github_run_target(&raw);
            let sanitized = sanitize_token(&raw, 64);
            prop_assert!(sanitized.chars().count() <= 64);
            prop_assert!(crate::typed_input::typed_line(&sanitized, false).is_ok());

            let limit = crate::messaging::max_inbox_text_chars(MessageDeliveryMode::MainTurn);
            let gh_line = github_run_completed_line(MAX_ID_SAMPLE, "Release", "owner/repo", 42, &raw, "Next.");
            prop_assert!(crate::typed_input::typed_line(&gh_line, false).is_ok());
            prop_assert!(inbox_line_exact(&gh_line, limit).is_ok());

            let exp_line = expired_line(MAX_ID_SAMPLE, "Release", &raw);
            prop_assert!(crate::typed_input::typed_line(&exp_line, false).is_ok());
            prop_assert!(inbox_line_exact(&exp_line, limit).is_ok());
        }
    }
}
