// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native zero-turn Claude Code `/usage` prober.
//!
//! Runs `claude` with strict zero-turn, zero-cost, tool-less, hook-less flags
//! (`--max-turns 0 -p /usage`) under `TZ=UTC`, verifies safety invariants on the
//! JSON payload, parses 5-hour and 7-day quota windows using pure-integer
//! Gregorian UTC date math (zero `chrono` dependency), and passively inspects
//! `<config_dir>/.claude.json` for the 5-hour limit reset offer flag.
//!
//! [`written`] has what the client wrote down by itself. Ask that first.

use crate::antigravity::{FIVE_HOUR_WINDOW_SECS, WEEKLY_WINDOW_SECS};
use crate::model_cache::FRESH_SECS;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vapor_proto::{
    AccountId, AccountRecord, BasisPoints, ProviderKind, QuotaGroup, QuotaWindow, UsageSnapshot,
};

mod written;
pub use written::{Written, written};

/// Isolation and safety flags for the zero-turn Claude `/usage` probe.
pub const CLAUDE_USAGE_FLAGS: [&str; 15] = [
    "--setting-sources",
    "",
    "--safe-mode",
    "--restricted",
    "--tools",
    "",
    "--disallowedTools",
    "mcp__*",
    "--strict-mcp-config",
    "--mcp-config",
    r#"{"mcpServers":{}}"#,
    "--settings",
    r#"{"disableAllHooks":true}"#,
    "--prompt-suggestions",
    "false",
];

/// Zero-turn JSON invocation arguments for the Claude `/usage` probe.
pub const CLAUDE_USAGE_ARGS: [&str; 7] = [
    "--no-session-persistence",
    "--output-format",
    "json",
    "--max-turns",
    "0",
    "-p",
    "/usage",
];

/// Maximum stdout bytes captured from the `claude` subprocess (2 MiB).
const MAX_SUBPROCESS_STREAM_BYTES: usize = 2 * 1024 * 1024;

/// Tolerance added to a quota window span when validating parsed reset timestamps (1 hour).
const RESET_WINDOW_SLACK_SECS: u64 = 3_600;

/// Upper bound on `observed_at_secs` accepted by calendar arithmetic (~year 100,000 CE)
/// so integer date conversions can never overflow even on arbitrary fuzzed inputs.
const MAX_SUPPORTED_EPOCH_SECS: u64 = 3_000_000_000_000;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Parsed result of a zero-turn Claude Code `/usage` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeUsageReport {
    pub snapshot: UsageSnapshot,
    pub fable_weekly: Option<QuotaWindow>,
    /// `None` when the client's settings can't say.
    pub five_hour_limit_reset_offered: Option<bool>,
    /// One complete, unambiguous native reading. A cached or partial snapshot
    /// can be displayed but cannot authorize a new summary before calibration.
    #[serde(skip)]
    pub summary_windows: Option<SummaryWindows>,
    /// Each reported base meter has one complete percentage. A reset date is optional.
    #[serde(skip)]
    pub reset_meter_verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryWindows {
    SessionAndWeek,
    /// The shared and Fable weeks have this same reset time.
    WeeklyOnly(u64),
}

use vapor_core::ranking::window_limited;

/// Whether a session or all-model weekly limit covers every Claude model.
pub fn account_limit(account: &AccountRecord, now_secs: u64) -> bool {
    account.provider == ProviderKind::Claude
        && vapor_core::ranking::account_limit(account, now_secs)
}

const CLAUDE_MODEL_GROUPS: [&str; 3] = ["fable", "opus", "sonnet"];

/// Only known family names go into a wrapper report, never arbitrary screen text.
pub fn model_limit_reason(name: &str) -> Option<&'static str> {
    match name
        .split_whitespace()
        .next()?
        .to_ascii_lowercase()
        .as_str()
    {
        "fable" => Some("Claude Fable limit reached"),
        "opus" => Some("Claude Opus limit reached"),
        "sonnet" => Some("Claude Sonnet limit reached"),
        _ => None,
    }
}

/// A session can name the model before its meter arrives. Keep the observation
/// separate from the usage numbers so it cannot change a forecast or spend a reset.
pub fn note_model_refusal(account: &mut AccountRecord, reason: &str, now: u64) -> bool {
    let Some(name) = CLAUDE_MODEL_GROUPS
        .into_iter()
        .find(|name| model_limit_reason(name) == Some(reason))
    else {
        return false;
    };
    crate::model_cache::record_refusal(account, name, now)
}

fn model_refused(account: &AccountRecord, family: Option<&str>, now: u64) -> bool {
    account.provider == ProviderKind::Claude
        && CLAUDE_MODEL_GROUPS.into_iter().any(|name| {
            family.is_none_or(|f| f.eq_ignore_ascii_case(name))
                && crate::model_cache::refused(account, name, now)
        })
}

/// Whether a Claude model's weekly allowance is exhausted. An unnamed model
/// checks for any exhausted model meter, for choosing between profiles when
/// Claude will select its own default. Older probes used "fable" for several
/// models and left the model list empty, so they cannot exclude a named model.
pub fn model_limit(account: &AccountRecord, family: Option<&str>, now_secs: u64) -> bool {
    model_limit_window(account, family, now_secs).is_some()
        || model_refused(account, family, now_secs)
}

/// The weeks that count for one Claude model alone, or those of every model.
pub(crate) fn model_weeks<'a>(
    account: &'a AccountRecord,
    family: Option<&str>,
) -> impl Iterator<Item = &'a QuotaWindow> {
    let usage = account.usage.as_ref();
    let usage = usage.filter(|_| account.provider == ProviderKind::Claude);
    let groups = usage.into_iter().flat_map(|usage| &usage.groups);
    groups
        .filter(move |group| {
            CLAUDE_MODEL_GROUPS.contains(&group.name.as_str())
                && family.is_none_or(|model| group.models.iter().any(|m| m == model))
        })
        .filter_map(|group| group.weekly.as_ref())
}

pub(crate) fn model_limit_window<'a>(
    account: &'a AccountRecord,
    family: Option<&str>,
    now_secs: u64,
) -> Option<&'a QuotaWindow> {
    let read = account.usage.as_ref()?.observed_at_secs;
    model_weeks(account, family)
        .filter(|window| window_limited(window, read, now_secs))
        .max_by_key(|window| (window.resets_at_secs.is_none(), window.resets_at_secs))
}

/// A fresh reading shows room for other models and a full named model.
pub fn only_model_limit(account: &AccountRecord, now_secs: u64) -> bool {
    account.provider == ProviderKind::Claude
        && account
            .usage
            .as_ref()
            .is_some_and(|usage| open_models(usage, now_secs) == Some(true))
}

/// A fresh reading shows room for at least one Claude model.
pub fn has_model_room(usage: &UsageSnapshot, now_secs: u64) -> bool {
    open_models(usage, now_secs).is_some()
}

/// When a model can run, say whether another model is full. Some plans
/// have only a weekly meter. A missing week never proves room.
fn open_models(usage: &UsageSnapshot, now_secs: u64) -> Option<bool> {
    // Require an observation within 15 minutes (matching ranking::window_limited's
    // FRESH_SECS and five default 3-minute probe intervals) so stale meters cannot pass as
    // current headroom.
    if !now_secs
        .checked_sub(usage.observed_at_secs)
        .is_some_and(|age| age <= FRESH_SECS)
    {
        return None;
    }
    let open = |w: &QuotaWindow| {
        w.used < BasisPoints::FULL && w.resets_at_secs.is_none_or(|reset| reset > now_secs)
    };
    if !usage.five_hour.as_ref().is_none_or(open) || !usage.weekly.as_ref().is_some_and(open) {
        return None;
    }
    let mut any_limited = false;
    let mut limited_families = [false; 3];
    for group in &usage.groups {
        if !CLAUDE_MODEL_GROUPS.contains(&group.name.as_str()) {
            continue;
        }
        if group
            .weekly
            .as_ref()
            .is_some_and(|window| window_limited(window, usage.observed_at_secs, now_secs))
        {
            if group.models.is_empty() {
                return None;
            }
            any_limited = true;
            for (slot, fam) in limited_families.iter_mut().zip(CLAUDE_MODEL_GROUPS) {
                if group.name == fam || group.models.iter().any(|m| m == fam) {
                    *slot = true;
                }
            }
        }
    }
    (!limited_families.into_iter().all(|full| full)).then_some(any_limited)
}

/// The Claude models a limit on `source` stopped: the model Claude's limit menu named
/// (`named`, such as `Fable`), else the models whose weekly meters are full while the
/// harness's all-model meters leave room ([`only_model_limit`]). Empty when neither says
/// the limit was on particular models.
pub fn limited_models(source: &AccountRecord, named: Option<&str>, now_secs: u64) -> Vec<String> {
    if let Some(family) = named.and_then(|name| name.split_whitespace().next()) {
        return vec![family.to_ascii_lowercase()];
    }
    if !only_model_limit(source, now_secs) {
        return Vec::new();
    }
    let Some(usage) = source.usage.as_ref() else {
        return Vec::new();
    };
    let mut models: Vec<String> = usage
        .groups
        .iter()
        .filter(|group| {
            group
                .weekly
                .as_ref()
                .is_some_and(|window| window_limited(window, usage.observed_at_secs, now_secs))
        })
        .flat_map(|group| group.models.iter().cloned())
        .collect();
    models.sort();
    models.dedup();
    models
}

/// The Claude harnesses whose meter for one of `models` is full. A session stopped at a
/// limit on those models would stop again on them at once, so a switch passes them over.
pub fn model_capped(
    accounts: &[AccountRecord],
    models: &[String],
    now_secs: u64,
) -> Vec<AccountId> {
    accounts
        .iter()
        .filter(|account| {
            models
                .iter()
                .any(|model| model_limit(account, Some(model.as_str()), now_secs))
        })
        .map(|account| account.id.clone())
        .collect()
}

/// Parses Claude CLI's `--output-format json` payload from a zero-turn `/usage`
/// invocation into a [`ClaudeUsageReport`].
///
/// Handles both a single JSON object and a JSON array of event objects.
/// Enforces zero-turn / zero-cost safety invariants before accepting any output.
///
/// An error goes into the log, so it never repeats what the client printed. That can name the
/// person.
pub fn parse_claude_usage_json(
    raw: &str,
    observed_at_secs: u64,
) -> Result<ClaudeUsageReport, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty Claude /usage JSON output".to_string());
    }

    let root: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid Claude /usage JSON: {e}"))?;

    let mut objects: Vec<&serde_json::Map<String, Value>> = Vec::new();
    match &root {
        Value::Object(map) => objects.push(map),
        Value::Array(items) => {
            for item in items {
                if let Some(map) = item.as_object() {
                    objects.push(map);
                }
            }
            if objects.is_empty() {
                return Err("Claude /usage JSON array contained no event objects".to_string());
            }
        }
        _ => {
            return Err(
                "Claude /usage JSON root must be an object or array of event objects".to_string(),
            );
        }
    }

    for obj in &objects {
        verify_zero_cost_invariants(obj)?;
    }

    let candidates = collect_usage_text_candidates(&objects);
    if candidates.is_empty() {
        return Err("no /usage text body found in Claude JSON output".to_string());
    }

    let mut parsed_windows: Option<ParsedUsageWindows> = None;
    for candidate in &candidates {
        let cleaned = clean_usage_text(candidate);
        let parsed = parse_usage_text(&cleaned, observed_at_secs);
        if parsed.five_hour.is_some() || parsed.weekly.is_some() || !parsed.groups.is_empty() {
            parsed_windows = Some(parsed);
            break;
        }
    }

    let Some(windows) = parsed_windows else {
        // Without a connection the client prints what went wrong instead.
        return Err("Claude Code showed no limits".to_string());
    };

    Ok(ClaudeUsageReport {
        summary_windows: summary_windows(&root, &candidates, &windows, observed_at_secs),
        reset_meter_verified: reset_meter_verified(&root, &candidates, &windows, observed_at_secs),
        fable_weekly: windows
            .groups
            .iter()
            .find(|group| group.name == "fable")
            .and_then(|group| group.weekly.clone()),
        snapshot: UsageSnapshot {
            observed_at_secs,
            five_hour: windows.five_hour,
            weekly: windows.weekly,
            groups: windows.groups,
            earned_reset_available: false,
        },
        five_hour_limit_reset_offered: None,
    })
}

/// Whether the client's settings for `config_dir` say that a reset of the five-hour limit is
/// on offer. `None` when there are settings that Vapor can't read.
pub fn limit_reset_offered(config_dir: &Path) -> Option<bool> {
    let file = crate::claude_auth::settings_file(config_dir);
    if let Ok(false) = file.try_exists() {
        return Some(false);
    }
    let settings: Value = written::read_json(&file)?;
    Some(reset_offered(&settings["cachedGrowthBookFeatures"]))
}

fn reset_offered(features: &Value) -> bool {
    features["tengu_cedar_ember"]["enabled"] == true
}

/// Runs `claude_bin` synchronously in a private `0700` temporary working directory
/// with [`CLAUDE_USAGE_FLAGS`], [`CLAUDE_USAGE_ARGS`], `TZ=UTC`, and optional
/// `CLAUDE_CONFIG_DIR`, enforcing `timeout` cleanly and cleaning up on exit.
///
/// `/usage` also searches the last week of conversations to say what used the limits. In a
/// busy login that is several gigabytes and takes minutes, so where the system can, the
/// client starts without its conversations.
pub fn probe_claude_usage_sync(
    claude_bin: &str,
    config_dir: Option<&Path>,
    observed_at_secs: u64,
    timeout: Duration,
) -> Result<ClaudeUsageReport, String> {
    let temp_dir = PrivateTempDir::create()?;

    let folder = config_dir
        .map(Path::to_owned)
        .or_else(crate::claude_auth::inherited_profile)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".claude")));
    let mut cmd = match folder {
        Some(folder) => vapor_os::process::without_folder(claude_bin, &folder.join("projects")),
        None => Command::new(claude_bin),
    };
    cmd.current_dir(temp_dir.path())
        .args(CLAUDE_USAGE_FLAGS)
        .args(CLAUDE_USAGE_ARGS)
        .env("TZ", "UTC");

    if let Some(dir) = config_dir {
        crate::claude_auth::use_folder(&mut cmd, claude_bin, dir);
    }

    let (status, stdout) = crate::native_output::read(cmd, timeout, MAX_SUBPROCESS_STREAM_BYTES)
        .map_err(|e| match e.kind() {
            ErrorKind::TimedOut => {
                format!("Claude Code took more than {} seconds", timeout.as_secs())
            }
            _ => format!("Claude Code gave no usable answer: {e}"),
        })?;

    if !status.success() {
        return Err(format!("Claude Code stopped with {status}"));
    }

    let stdout = String::from_utf8(stdout)
        .map_err(|e| format!("claude /usage stdout was not valid UTF-8: {e}"))?;

    let mut report = parse_claude_usage_json(&stdout, observed_at_secs)?;
    report.five_hour_limit_reset_offered = config_dir.and_then(limit_reset_offered);
    Ok(report)
}

pub(crate) fn read_bounded<R: Read>(mut reader: R, limit: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take((limit as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading subprocess stream: {e}"))?;
    if buf.len() > limit {
        buf.truncate(limit);
    }
    Ok(buf)
}

pub(crate) struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    pub(crate) fn create() -> Result<Self, String> {
        let base = std::env::temp_dir();
        let pid = std::process::id();

        for _ in 0..32 {
            let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let candidate = base.join(format!("vapor-claude-usage-{pid}-{nanos}-{seq}"));

            let res = create_private_dir(&candidate);
            match res {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "failed to create private temp dir {}: {e}",
                        candidate.display()
                    ));
                }
            }
        }

        Err("failed to allocate unique private temp dir".to_string())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A temporary folder for one test, removed when it drops, a failing test included.
/// [`PrivateTempDir`] makes a new folder and moves to another name when one exists,
/// so a folder left by an earlier process with the same id is never reused.
#[cfg(test)]
pub(crate) struct TestDir(PrivateTempDir);

#[cfg(test)]
impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.0.path()
    }
}

#[cfg(test)]
pub(crate) fn test_dir() -> TestDir {
    TestDir(PrivateTempDir::create().expect("create temp dir"))
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)
}

fn verify_zero_cost_invariants(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    if obj.get("is_error").and_then(Value::as_bool) == Some(true) {
        return Err("Claude /usage JSON reported is_error=true".to_string());
    }

    if let Some(num_turns) = obj.get("num_turns") {
        let ok = match num_turns {
            Value::Null => true,
            Value::Number(n) => {
                n.as_u64() == Some(0) || n.as_i64() == Some(0) || n.as_f64() == Some(0.0)
            }
            _ => false,
        };
        if !ok {
            return Err("zero-turn invariant violated: num_turns".to_string());
        }
    }

    for cost_key in ["total_cost_usd", "cost_usd"] {
        if let Some(cost) = obj.get(cost_key)
            && !is_zero_or_null_nonneg_number(cost)
        {
            return Err(format!("zero-cost invariant violated: {cost_key}"));
        }
    }

    if let Some(api_ms) = obj.get("duration_api_ms")
        && !is_zero_or_null_nonneg_number(api_ms)
    {
        return Err("zero-API invariant violated: duration_api_ms".to_string());
    }

    for model_key in ["modelUsage", "model_usage"] {
        if let Some(model_usage) = obj.get(model_key) {
            let empty = match model_usage {
                Value::Null => true,
                Value::Object(m) => m.is_empty(),
                Value::Array(a) => a.is_empty(),
                _ => false,
            };
            if !empty {
                return Err(format!(
                    "zero-model-usage invariant violated: {model_key} is non-empty"
                ));
            }
        }
    }

    if let Some(usage) = obj.get("usage") {
        verify_zero_token_usage(usage)?;
    }
    if let Some(msg_usage) = obj.get("message").and_then(|m| m.get("usage")) {
        verify_zero_token_usage(msg_usage)?;
    }

    for token_key in [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "total_tokens",
    ] {
        if let Some(val) = obj.get(token_key)
            && !is_zero_or_null_nonneg_number(val)
        {
            return Err(format!("zero-token invariant violated: {token_key}"));
        }
    }

    Ok(())
}

fn verify_zero_token_usage(usage: &Value) -> Result<(), String> {
    match usage {
        Value::Null => Ok(()),
        Value::Object(map) => {
            for val in map.values() {
                if val.is_number() && !is_zero_or_null_nonneg_number(val) {
                    return Err("zero-token invariant violated: usage".to_string());
                }
                if let Value::Object(nested) = val {
                    for sub_val in nested.values() {
                        if sub_val.is_number() && !is_zero_or_null_nonneg_number(sub_val) {
                            return Err("zero-token invariant violated: usage".to_string());
                        }
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_zero_or_null_nonneg_number(val: &Value) -> bool {
    match val {
        Value::Null => true,
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                u == 0
            } else if let Some(i) = n.as_i64() {
                i == 0
            } else if let Some(f) = n.as_f64() {
                f.is_finite() && f == 0.0
            } else {
                false
            }
        }
        _ => false,
    }
}

fn collect_usage_text_candidates(objects: &[&serde_json::Map<String, Value>]) -> Vec<String> {
    let mut prioritized = Vec::new();
    let mut fallback = Vec::new();

    for obj in objects {
        let is_result_like = obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "result" || t.contains("local"));

        let mut extracted = Vec::new();
        for key in ["result", "output", "text"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                extracted.push(s.to_string());
            }
        }

        if let Some(content) = obj.get("content") {
            extract_content_strings(content, &mut extracted);
        }
        if let Some(msg) = obj.get("message") {
            if let Some(content) = msg.get("content") {
                extract_content_strings(content, &mut extracted);
            }
            if let Some(text) = msg.get("text").and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                extracted.push(text.to_string());
            }
        }

        for text in extracted {
            let lower = text.to_ascii_lowercase();
            if is_result_like || lower.contains("current session") || lower.contains("current week")
            {
                prioritized.push(text);
            } else {
                fallback.push(text);
            }
        }
    }

    prioritized.extend(fallback);
    prioritized
}

fn extract_content_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            if !s.trim().is_empty() {
                out.push(s.clone());
            }
        }
        Value::Array(items) => {
            let mut joined = String::new();
            for item in items {
                match item {
                    Value::String(s) => {
                        if !joined.is_empty() {
                            joined.push('\n');
                        }
                        joined.push_str(s);
                    }
                    Value::Object(map) => {
                        for key in ["text", "content", "output"] {
                            if let Some(s) = map.get(key).and_then(Value::as_str) {
                                if !joined.is_empty() {
                                    joined.push('\n');
                                }
                                joined.push_str(s);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !joined.trim().is_empty() {
                out.push(joined);
            }
        }
        Value::Object(map) => {
            for key in ["text", "content", "output"] {
                if let Some(s) = map.get(key).and_then(Value::as_str)
                    && !s.trim().is_empty()
                {
                    out.push(s.to_string());
                }
            }
        }
        _ => {}
    }
}

fn clean_usage_text(raw: &str) -> String {
    let stripped = strip_ansi(raw);
    let unwrapped = if let Some(start) = stripped.find("<local-command-stdout>") {
        let after = &stripped[start + "<local-command-stdout>".len()..];
        if let Some(end) = after.find("</local-command-stdout>") {
            &after[..end]
        } else {
            after
        }
    } else {
        stripped.as_str()
    };
    unwrapped.replace('\r', "")
}

pub(crate) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }

    out
}

#[derive(Debug, Default)]
struct ParsedUsageWindows {
    five_hour: Option<QuotaWindow>,
    weekly: Option<QuotaWindow>,
    groups: Vec<QuotaGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageSection {
    WeeklyAll,
    WeeklyModel(&'static str),
    FiveHour,
    Other,
}

#[derive(Debug, Default)]
struct SectionAccumulator {
    used: Option<BasisPoints>,
    resets_at_secs: Option<u64>,
}

fn parse_usage_text(text: &str, observed_at_secs: u64) -> ParsedUsageWindows {
    let mut current_section: Option<UsageSection> = None;
    let mut five_hour = SectionAccumulator::default();
    let mut weekly_all = SectionAccumulator::default();
    let mut models = BTreeMap::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        let (section_change, remainder) = classify_section_header(line);
        let body = if let Some(sec) = section_change {
            current_section = Some(sec);
            remainder
        } else {
            line
        };

        let Some(sec) = current_section else {
            continue;
        };
        if sec == UsageSection::Other || body.is_empty() {
            continue;
        }

        let (acc, span) = match sec {
            UsageSection::FiveHour => (&mut five_hour, FIVE_HOUR_WINDOW_SECS),
            UsageSection::WeeklyAll => (&mut weekly_all, WEEKLY_WINDOW_SECS),
            UsageSection::WeeklyModel(name) => {
                (models.entry(name).or_default(), WEEKLY_WINDOW_SECS)
            }
            UsageSection::Other => continue,
        };

        if acc.used.is_none()
            && let Some(bps) = parse_percent_used(body)
        {
            acc.used = Some(bps);
        }
        if acc.resets_at_secs.is_none()
            && let Some(label) = extract_reset_label(body)
        {
            acc.resets_at_secs = parse_utc_reset_label(label, observed_at_secs, span);
        }
    }

    let to_window = |acc: SectionAccumulator, window_secs: u64| {
        acc.used.map(|used| QuotaWindow {
            used,
            resets_at_secs: acc.resets_at_secs,
            window_secs,
        })
    };

    ParsedUsageWindows {
        five_hour: to_window(five_hour, FIVE_HOUR_WINDOW_SECS),
        weekly: to_window(weekly_all, WEEKLY_WINDOW_SECS),
        groups: models
            .into_iter()
            .filter_map(|(name, reading)| {
                Some(QuotaGroup {
                    name: name.into(),
                    models: vec![name.into()],
                    five_hour: None,
                    weekly: Some(to_window(reading, WEEKLY_WINDOW_SECS)?),
                })
            })
            .collect(),
    }
}

fn reset_meter_verified(
    root: &Value,
    candidates: &[String],
    windows: &ParsedUsageWindows,
    observed: u64,
) -> bool {
    if candidates.len() != 1
        || root["type"] != "result"
        || root["subtype"] != "success"
        || root["is_error"] != false
        || root["num_turns"].as_u64() != Some(0)
        || root["duration_api_ms"].as_u64() != Some(0)
        || root["total_cost_usd"].as_f64() != Some(0.0)
    {
        return false;
    }
    let Some(text) = root["result"].as_str() else {
        return false;
    };
    let text = strip_ansi(text);
    let check = |section, window: Option<&QuotaWindow>| {
        let mut lines = text.lines().map(str::trim).filter_map(|line| {
            let (header, body) = classify_section_header(line);
            (header == Some(section)).then_some(body)
        });
        match (window, lines.next(), lines.next()) {
            (None, None, None) => true,
            (Some(window), Some(body), None) if window.resets_at_secs.is_none() => {
                // A native percentage can stand alone. A broken or wrapped date cannot.
                body.strip_suffix("% used").is_some_and(|percent| {
                    (percent == "0" || !percent.starts_with('0'))
                        && percent.bytes().all(|c| c.is_ascii_digit())
                        && parse_percent_to_bps(percent) == Some(window.used)
                })
            }
            (Some(window), Some(body), None) => {
                confirm_meter_line(section, body, window, observed).is_some()
                    && window
                        .resets_at_secs
                        .is_some_and(|at| at > observed && at - observed <= window.window_secs)
            }
            _ => false,
        }
    };
    !text.lines().any(|line| {
        line.to_ascii_lowercase().contains("% used")
            && !matches!(
                classify_section_header(line.trim()).0,
                Some(
                    UsageSection::FiveHour | UsageSection::WeeklyAll | UsageSection::WeeklyModel(_)
                )
            )
    }) && check(UsageSection::FiveHour, windows.five_hour.as_ref())
        && check(UsageSection::WeeklyAll, windows.weekly.as_ref())
}

fn confirm_meter_line(
    section: UsageSection,
    body: &str,
    window: &QuotaWindow,
    observed: u64,
) -> Option<()> {
    let (percent, rest) = body.split_once("% used · ")?;
    let label = if section == UsageSection::WeeklyAll
        && let Some(day) = rest.strip_prefix("day ")
    {
        let (day, label) = day.split_once(" of 7 · ")?;
        (1..=7)
            .contains(&day.parse::<u8>().ok()?)
            .then_some(label)?
    } else {
        rest
    };
    if !percent.bytes().all(|c| c.is_ascii_digit())
        || parse_percent_to_bps(percent)? != window.used
        || window.resets_at_secs? <= observed
        || parse_utc_reset_label(label.strip_prefix("resets ")?, observed, window.window_secs)?
            != window.resets_at_secs?
    {
        return None;
    }
    Some(())
}

// The display parser tolerates wrapped, partial, and duplicate readings.
// Spending before calibration requires each bar exactly once in one result.
fn summary_windows(
    root: &Value,
    candidates: &[String],
    windows: &ParsedUsageWindows,
    observed: u64,
) -> Option<SummaryWindows> {
    if candidates.len() != 1
        || root["type"] != "result"
        || root["subtype"] != "success"
        || root["is_error"] != false
        || root["num_turns"].as_u64()? != 0
        || root["duration_api_ms"].as_u64()? != 0
        || root["total_cost_usd"].as_f64()? != 0.0
    {
        return None;
    }
    let text = strip_ansi(root["result"].as_str()?);
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .peekable();
    let heading = "You are currently using your subscription to power your Claude Code usage";
    let subscription = lines.next_if_eq(&heading).is_some();
    let mut confirm = |section, window: &QuotaWindow| {
        let (header, body) = classify_section_header(lines.next()?);
        (header == Some(section)).then_some(())?;
        confirm_meter_line(section, body, window, observed)
    };
    if let Some(session) = &windows.five_hour {
        confirm(UsageSection::FiveHour, session)?;
    }
    let shared = windows.weekly.as_ref()?;
    confirm(UsageSection::WeeklyAll, shared)?;
    let fable = match windows.groups.as_slice() {
        [] => None,
        [group] if group.name == "fable" => {
            let meter = group.weekly.as_ref()?;
            confirm(UsageSection::WeeklyModel("fable"), meter)?;
            Some(meter)
        }
        _ => return None,
    };
    if lines.any(|s| {
        let lower = s.to_ascii_lowercase();
        lower.starts_with("current ") || lower.starts_with("session ") || lower.contains("% used")
    }) {
        return None;
    }
    if windows.five_hour.is_some() {
        return Some(SummaryWindows::SessionAndWeek);
    }
    let reset = shared.resets_at_secs?;
    (subscription && shared.used < BasisPoints::FULL && fable?.resets_at_secs == Some(reset))
        .then_some(SummaryWindows::WeeklyOnly(reset))
}

fn classify_section_header(line: &str) -> (Option<UsageSection>, &str) {
    let lower = line.to_ascii_lowercase();

    let prefixes: [(&str, UsageSection); 5] = [
        ("current session", UsageSection::FiveHour),
        ("current week (all models)", UsageSection::WeeklyAll),
        ("current week (fable)", UsageSection::WeeklyModel("fable")),
        ("current week (sonnet)", UsageSection::WeeklyModel("sonnet")),
        ("current week (opus)", UsageSection::WeeklyModel("opus")),
    ];

    for (prefix, section) in prefixes {
        if lower.starts_with(prefix) {
            let rest = line[prefix.len()..].trim_start();
            let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
            return (Some(section), rest);
        }
    }

    if lower.starts_with("current week (") || lower.starts_with("extra usage") {
        return (Some(UsageSection::Other), "");
    }

    (None, line)
}

fn parse_percent_used(text: &str) -> Option<BasisPoints> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0;

    while let Some(rel) = lower[search_from..].find('%') {
        let pct_idx = search_from + rel;
        let after = lower[pct_idx + 1..].trim_start();
        let is_used = after.starts_with("used")
            && after[4..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());

        if is_used {
            let mut start = pct_idx;
            let mut seen_dot = false;
            while start > 0 {
                let b = bytes[start - 1];
                if b.is_ascii_digit() {
                    start -= 1;
                } else if b == b'.' && !seen_dot {
                    seen_dot = true;
                    start -= 1;
                } else {
                    break;
                }
            }
            if start < pct_idx {
                let num_str = &lower[start..pct_idx];
                if let Some(bps) = parse_percent_to_bps(num_str) {
                    return Some(bps);
                }
            }
        }

        search_from = pct_idx + 1;
    }

    None
}

fn parse_percent_to_bps(num_str: &str) -> Option<BasisPoints> {
    if let Some((int_s, frac_s)) = num_str.split_once('.') {
        if int_s.is_empty() || frac_s.is_empty() || !int_s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if !frac_s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let int_part: u32 = int_s.parse().ok()?;
        if int_part > 100 {
            return None;
        }
        let frac_bytes = frac_s.as_bytes();
        let tenths = u32::from(frac_bytes[0] - b'0');
        let hundredths = if frac_bytes.len() >= 2 {
            u32::from(frac_bytes[1] - b'0')
        } else {
            0
        };
        let total = int_part * 100 + tenths * 10 + hundredths;
        if total > 10_000 {
            return None;
        }
        Some(BasisPoints(total as u16))
    } else {
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let pct: u32 = num_str.parse().ok()?;
        if pct > 100 {
            return None;
        }
        Some(BasisPoints((pct * 100) as u16))
    }
}

fn extract_reset_label(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("resets")?;
    let after = &text[idx + "resets".len()..];
    let first = after.chars().next()?;
    if first.is_ascii_alphanumeric() {
        return None;
    }
    let trimmed = after
        .trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '-' || c == '·')
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.' || c == ',');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Parses a UTC reset label from Claude Code `/usage` output, or from a refusal of Codex,
/// into Unix epoch seconds using pure integer Gregorian calendar math.
///
/// Supported label shapes:
/// - `3pm (UTC)` / `9:30am (UTC)`
/// - `Tue at 9:30am (UTC)`
/// - `Nov 28 at 2am (UTC)` / `Dec 10 at 12am (UTC)`
/// - `Dec 27th, 2026 10:24 AM (UTC)`, from Codex
///
/// Rejects non-UTC timezone suffixes, invalid calendar dates (e.g., Feb 29 on a
/// non-leap year), and resolved timestamps more than `span + 3600` seconds away
/// from `observed_at_secs`.
pub fn parse_utc_reset_label(label: &str, observed_at_secs: u64, span_secs: u64) -> Option<u64> {
    if observed_at_secs > MAX_SUPPORTED_EPOCH_SECS {
        return None;
    }

    let core = strip_utc_suffix(label)?;
    if core.is_empty() {
        return None;
    }

    let obs_day = (observed_at_secs / 86_400) as i64;
    let max_ts = observed_at_secs
        .saturating_add(span_secs)
        .saturating_add(RESET_WINDOW_SLACK_SECS);

    let candidate = if let Some(time_secs) = parse_12h_time(core) {
        // Shape A: `3pm (UTC)`, `9:30am (UTC)`
        let mut ts = (obs_day * 86_400) as u64 + time_secs;
        if ts < observed_at_secs {
            ts = ts.checked_add(86_400)?;
        }
        ts
    } else {
        let (date_part, time_part) = split_date_and_time(core)?;
        let is_year = |word: &str| word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit());
        let dated = time_part.split_once(' ').filter(|(word, _)| is_year(word));
        let (named_year, time_part) = dated.map_or((None, time_part), |(year, time)| {
            (year.parse::<i64>().ok(), time)
        });
        let time_secs = parse_12h_time(time_part)?;

        if let Some(target_wd) = parse_weekday(date_part) {
            // Shape B: `Tue at 9:30am (UTC)`
            let obs_wd = (obs_day + 4).rem_euclid(7) as u32;
            let delta_days = i64::from((target_wd + 7 - obs_wd) % 7);
            let mut ts = ((obs_day + delta_days) * 86_400) as u64 + time_secs;
            if ts < observed_at_secs {
                ts = ts.checked_add(7 * 86_400)?;
            }
            ts
        } else if let Some((month, day)) = parse_month_day(date_part) {
            // Shape C: `Nov 28 at 2am (UTC)`, `Dec 27th, 2026 10:24 AM (UTC)`
            let (obs_year, _, _) = civil_from_days(obs_day);
            let mut resolved = None;
            for year in [obs_year, obs_year + 1] {
                if day == 0 || day > days_in_month(year, month) {
                    continue;
                }
                let days = days_from_civil(year, month, day);
                if days < 0 || named_year.is_some_and(|named| named != year) {
                    continue;
                }
                let ts = (days as u64).checked_mul(86_400)?.checked_add(time_secs)?;
                if ts >= observed_at_secs {
                    resolved = Some(ts);
                    break;
                }
            }
            resolved?
        } else {
            return None;
        }
    };

    if candidate < observed_at_secs || candidate > max_ts {
        return None;
    }

    Some(candidate)
}

fn strip_utc_suffix(label: &str) -> Option<&str> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.ends_with(')') {
        let open = trimmed.rfind('(')?;
        let tz = trimmed[open + 1..trimmed.len() - 1].trim();
        if !tz.eq_ignore_ascii_case("utc") {
            return None;
        }
        return Some(trimmed[..open].trim());
    }

    // Also accept a trailing ` UTC` without parentheses.
    let lower = trimmed.to_ascii_lowercase();
    if let Some(prefix) = lower.strip_suffix(" utc") {
        return Some(trimmed[..prefix.len()].trim());
    }

    None
}

fn split_date_and_time(core: &str) -> Option<(&str, &str)> {
    let lower = core.to_ascii_lowercase();
    if let Some(idx) = lower.find(" at ") {
        let date_part = core[..idx].trim().trim_end_matches(',');
        let time_part = core[idx + 4..].trim();
        if !date_part.is_empty() && !time_part.is_empty() {
            return Some((date_part, time_part));
        }
    }
    if let Some((date_part, time_part)) = core.split_once(',') {
        let date_part = date_part.trim();
        let time_part = time_part.trim();
        if !date_part.is_empty() && !time_part.is_empty() {
            return Some((date_part, time_part));
        }
    }
    None
}

pub(crate) fn parse_12h_time(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 3 {
        return None;
    }
    let split_at = s.len() - 2;
    if !s.is_char_boundary(split_at) {
        return None;
    }
    let (digits, suffix) = s.split_at(split_at);
    let is_pm = if suffix.eq_ignore_ascii_case("am") {
        false
    } else if suffix.eq_ignore_ascii_case("pm") {
        true
    } else {
        return None;
    };

    let digits = digits.trim();
    let (hour_str, min_str) = match digits.split_once(':') {
        Some((h, m)) => (h, Some(m)),
        None => (digits, None),
    };

    if hour_str.is_empty() || !hour_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour12: u64 = hour_str.parse().ok()?;
    if !(1..=12).contains(&hour12) {
        return None;
    }

    let minute: u64 = match min_str {
        Some(m) => {
            if m.len() != 2 || !m.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed: u64 = m.parse().ok()?;
            if parsed >= 60 {
                return None;
            }
            parsed
        }
        None => 0,
    };

    let hour24 = match (hour12, is_pm) {
        (12, false) => 0,
        (12, true) => 12,
        (h, false) => h,
        (h, true) => h + 12,
    };

    Some(hour24 * 3_600 + minute * 60)
}

fn parse_weekday(raw: &str) -> Option<u32> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sun" | "sunday" => Some(0),
        "mon" | "monday" => Some(1),
        "tue" | "tues" | "tuesday" => Some(2),
        "wed" | "wednesday" => Some(3),
        "thu" | "thur" | "thurs" | "thursday" => Some(4),
        "fri" | "friday" => Some(5),
        "sat" | "saturday" => Some(6),
        _ => None,
    }
}

pub(crate) fn parse_month_day(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.split_whitespace();
    let month_str = parts.next()?;
    let day_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let month = match month_str.to_ascii_lowercase().as_str() {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return None,
    };

    let ordinal = ["st", "nd", "rd", "th"];
    let bare = ordinal.iter().find_map(|end| day_str.strip_suffix(end));
    let day_str = bare.unwrap_or(day_str);
    if day_str.is_empty() || !day_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day: u32 = day_str.parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }

    Some((month, day))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub(crate) fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm: days since 1970-01-01.
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's days-to-civil algorithm: returns `(year, month 1..=12, day 1..=31)`.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn a_display_meter_cannot_authorize_a_reset_when_it_merges_two_readings() {
        let observed = days_from_civil(2026, 12, 22) as u64 * 86_400 + 12 * 3600;
        let read = |body: &str| {
            parse_claude_usage_json(
                &json!({
                    "type":"result", "subtype":"success", "is_error":false, "num_turns":0,
                    "duration_api_ms":0, "total_cost_usd":0.0, "result":body,
                })
                .to_string(),
                observed,
            )
            .unwrap()
        };
        assert!(
            read("Current week (all models): 100% used · resets Wed at 3pm (UTC)")
                .reset_meter_verified
        );
        let idle = read("Current session: 0% used\nCurrent week (all models): 0% used");
        assert!(idle.reset_meter_verified);
        assert_eq!(idle.snapshot.weekly.unwrap().resets_at_secs, None);
        assert!(
            read("Current session: 23% used\nCurrent week (all models): 45% used")
                .reset_meter_verified
        );
        for line in ["101% used", "00% used", "0% used · resets"] {
            assert!(
                !read(&format!(
                    "Current session: {line}\nCurrent week (all models): 0% used"
                ))
                .reset_meter_verified
            );
        }
        let duplicate = read(
            "Current week (all models): 100% used\nCurrent week (all models): 25% used · resets Wed at 3pm (UTC)",
        );
        assert_eq!(duplicate.snapshot.weekly.unwrap().used, BasisPoints::FULL);
        assert!(!duplicate.reset_meter_verified);
        assert!(
            !read("Current week (all models): 100% used\nresets Wed at 3pm (UTC)")
                .reset_meter_verified
        );
        assert!(
            !read("Current week (all models): 100% used · 25% used · resets Wed at 3pm (UTC)")
                .reset_meter_verified
        );
        assert!(
            !read("Current week (all models): 100% used · resets Wed at 3pm (UTC)\n25% used")
                .reset_meter_verified
        );
    }

    #[test]
    fn a_test_folder_is_new_and_goes_when_the_test_fails() {
        let (first, second) = (test_dir(), test_dir());
        assert_ne!(first.to_path_buf(), second.to_path_buf());
        assert_eq!(fs::read_dir(&*first).unwrap().count(), 0);
        let mut path = None;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let root = test_dir();
            fs::write(root.join("leftover"), "x").unwrap();
            path = Some(root.to_path_buf());
            std::panic::resume_unwind(Box::new("the test failed"));
        }));
        assert!(unwound.is_err());
        let path = path.unwrap();
        assert!(!path.exists(), "{} was left behind", path.display());
        let kept = first.to_path_buf();
        drop(first);
        assert!(!kept.exists());
    }

    fn utc_ts(year: i64, month: u32, day: u32, hour: u64, minute: u64, sec: u64) -> u64 {
        let days = days_from_civil(year, month, day);
        assert!(days >= 0);
        (days as u64) * 86_400 + hour * 3_600 + minute * 60 + sec
    }

    #[test]
    fn a_weekly_only_report_requires_complete_dated_native_meters() {
        let now = utc_ts(2026, 11, 24, 12, 0, 0);
        let intro = "You are currently using your subscription to power your Claude Code usage";
        let shared = "Current week (all models): 54% used · resets Wed at 3pm (UTC)";
        let fable = "Current week (Fable): 100% used · resets Wed at 3pm (UTC)";
        let text = format!("{intro}\n\n{shared}\n\n{fable}");
        let response = |body: &str| {
            json!({
                "type":"result","subtype":"success","is_error":false,
                "num_turns":0,"total_cost_usd":0,"duration_api_ms":0,"result":body
            })
        };
        let parse = |v: &Value| parse_claude_usage_json(&v.to_string(), now).unwrap();
        let good = response(&text);
        let report = parse(&good);
        assert_eq!(
            report.summary_windows,
            Some(SummaryWindows::WeeklyOnly(utc_ts(2026, 11, 25, 15, 0, 0)))
        );
        assert_eq!(report.snapshot.five_hour, None);
        let day = text.replacen(" · resets ", " · day 5 of 7 · resets ", 1);
        assert_eq!(
            parse(&response(&day)).summary_windows,
            report.summary_windows
        );
        let open = parse(&response(&day.replace("100% used", "92% used")));
        assert_eq!(open.summary_windows, report.summary_windows);
        let saved = serde_json::to_value(&report).unwrap();
        assert!(saved.get("summary_windows").is_none());
        assert!(
            serde_json::from_value::<ClaudeUsageReport>(saved)
                .unwrap()
                .summary_windows
                .is_none()
        );
        for body in [
            text.replace(intro, ""),
            day.replace("day 5", "day 9"),
            text.replace("54%", "unknown 54%"),
            format!("{text}\nCurrent session: unavailable"),
            format!("<local-command-stdout>{text}</local-command-stdout>"),
            text.replace(shared, &format!("Current session: unavailable\n{shared}")),
            text.replace(shared, &format!("Session quota: unavailable\n{shared}")),
            text.replace(shared, &format!("{shared}\n{shared}")),
            text.replace("54% used", "100% used"),
            text.replace("Fable", "Sonnet"),
            text.replace(" · resets Wed at 3pm (UTC)", ""),
            text.replacen("3pm", "4pm", 1),
            format!("{text}\nCurrent session: 100% used"),
            format!("{text}\nCurrent week (sonnet): 100% used"),
        ] {
            assert_eq!(parse(&response(&body)).summary_windows, None, "{body}");
        }
        for field in [
            "num_turns",
            "duration_api_ms",
            "total_cost_usd",
            "type",
            "subtype",
            "is_error",
        ] {
            let mut incomplete = good.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert_eq!(parse(&incomplete).summary_windows, None, "{field}");
        }
        let mut contradictory = good.clone();
        contradictory["output"] = json!("Current session: 100% used");
        let displayed = parse(&contradictory);
        assert_eq!(displayed.snapshot, report.snapshot);
        assert_eq!(displayed.summary_windows, None, "extra native quota source");

        let mut failed = good.clone();
        failed["is_error"] = json!(true);
        assert!(
            parse_claude_usage_json(&failed.to_string(), now)
                .ok()
                .and_then(|r| r.summary_windows)
                .is_none()
        );
        assert_eq!(
            parse(&json!([good, response("Current session: 100% used")])).summary_windows,
            None
        );
    }

    #[test]
    fn utc_reset_label_time_only() {
        let obs = utc_ts(2026, 11, 24, 12, 15, 0);
        assert_eq!(
            parse_utc_reset_label("3pm (UTC)", obs, FIVE_HOUR_WINDOW_SECS),
            Some(utc_ts(2026, 11, 24, 15, 0, 0))
        );

        // Midnight wrap for a 5h window: observed 22:00, resets 1:30am next day.
        let late = utc_ts(2026, 11, 24, 22, 0, 0);
        assert_eq!(
            parse_utc_reset_label("1:30am (UTC)", late, FIVE_HOUR_WINDOW_SECS),
            Some(utc_ts(2026, 11, 25, 1, 30, 0))
        );

        // Rejects non-UTC timezone.
        assert_eq!(
            parse_utc_reset_label("3pm (PST)", obs, FIVE_HOUR_WINDOW_SECS),
            None
        );

        // Rejects timestamp beyond span + 3600s.
        assert_eq!(
            parse_utc_reset_label("11pm (UTC)", obs, FIVE_HOUR_WINDOW_SECS),
            None
        );
    }

    #[test]
    fn utc_reset_label_weekday_and_time() {
        // 2026-11-24 is a Tuesday. Observed Sun 2026-11-22 10:00 UTC -> Tue 2026-11-24 09:30 UTC.
        let obs = utc_ts(2026, 11, 22, 10, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Tue at 9:30am (UTC)", obs, WEEKLY_WINDOW_SECS),
            Some(utc_ts(2026, 11, 24, 9, 30, 0))
        );

        // Same weekday earlier time wraps to next week (+7d, still within 7d + 1h).
        let tue_afternoon = utc_ts(2026, 11, 24, 15, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Tue at 9:30am (UTC)", tue_afternoon, WEEKLY_WINDOW_SECS),
            Some(utc_ts(2026, 12, 1, 9, 30, 0))
        );
    }

    #[test]
    fn utc_reset_label_month_day_and_year_wrap() {
        let obs = utc_ts(2026, 11, 24, 12, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Nov 28 at 2am (UTC)", obs, WEEKLY_WINDOW_SECS),
            Some(utc_ts(2026, 11, 28, 2, 0, 0))
        );

        // Dec -> Jan year-boundary wrap.
        let dec_obs = utc_ts(2026, 12, 29, 10, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Jan 3 at 12am (UTC)", dec_obs, WEEKLY_WINDOW_SECS),
            Some(utc_ts(2027, 1, 3, 0, 0, 0))
        );

        // Label more than 7d + 1h away is rejected.
        assert_eq!(
            parse_utc_reset_label("Dec 10 at 12am (UTC)", obs, WEEKLY_WINDOW_SECS),
            None
        );
    }

    #[test]
    fn utc_reset_label_in_the_words_of_codex() {
        let obs = utc_ts(2026, 12, 29, 12, 0, 0);
        for (label, at) in [
            ("Dec 31st, 2026 6:02 PM (UTC)", (2026, 12, 31, 18, 2)),
            ("Jan 2nd, 2027 9:05 AM (UTC)", (2027, 1, 2, 9, 5)),
            ("jan 3rd, 2027 12:24 am (UTC)", (2027, 1, 3, 0, 24)),
            ("Jan 4th, 2027 12:24 PM (UTC)", (2027, 1, 4, 12, 24)),
        ] {
            let (year, month, day, hour, minute) = at;
            let expected = utc_ts(year, month, day, hour, minute, 0);
            let read = parse_utc_reset_label(label, obs, WEEKLY_WINDOW_SECS);
            assert_eq!(read, Some(expected), "{label}");
        }
        // The year is the one that it names, and nothing else stands before the time.
        for label in [
            "Jan 2nd, 2026 9:05 AM (UTC)",
            "Jan 2nd, 2028 9:05 AM (UTC)",
            "Jan 2nd, 27 9:05 AM (UTC)",
            "Jan 2ish, 2027 9:05 AM (UTC)",
        ] {
            let read = parse_utc_reset_label(label, obs, WEEKLY_WINDOW_SECS);
            assert_eq!(read, None, "{label}");
        }
    }

    #[test]
    fn utc_reset_label_leap_day_feb_29() {
        // 2028 is a leap year.
        let leap_obs = utc_ts(2028, 2, 26, 12, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Feb 29 at 2am (UTC)", leap_obs, WEEKLY_WINDOW_SECS),
            Some(utc_ts(2028, 2, 29, 2, 0, 0))
        );

        // 2027 is NOT a leap year -> Feb 29 must be rejected.
        let non_leap_obs = utc_ts(2027, 2, 26, 12, 0, 0);
        assert_eq!(
            parse_utc_reset_label("Feb 29 at 2am (UTC)", non_leap_obs, WEEKLY_WINDOW_SECS),
            None
        );
    }

    #[test]
    fn zero_turn_and_zero_cost_guards_reject_billable_payloads() {
        let obs = utc_ts(2026, 11, 24, 12, 0, 0);
        let base_text = "Current session: 10% used · resets 3pm (UTC)\nCurrent week (all models): 20% used · resets Nov 28 at 2am (UTC)";

        let with_turn = json!({
            "type": "result",
            "num_turns": 1,
            "total_cost_usd": 0.0,
            "duration_api_ms": 0,
            "modelUsage": {},
            "result": base_text
        })
        .to_string();
        assert!(parse_claude_usage_json(&with_turn, obs).is_err());

        let with_cost = json!({
            "type": "result",
            "num_turns": 0,
            "total_cost_usd": 0.01,
            "duration_api_ms": 0,
            "modelUsage": {},
            "result": base_text
        })
        .to_string();
        assert!(parse_claude_usage_json(&with_cost, obs).is_err());

        let with_api_ms = json!({
            "type": "result",
            "num_turns": 0,
            "total_cost_usd": 0.0,
            "duration_api_ms": 50,
            "modelUsage": {},
            "result": base_text
        })
        .to_string();
        assert!(parse_claude_usage_json(&with_api_ms, obs).is_err());

        let with_model_usage = json!({
            "type": "result",
            "num_turns": 0,
            "total_cost_usd": 0.0,
            "duration_api_ms": 0,
            "modelUsage": { "claude-sonnet": { "inputTokens": 1 } },
            "result": base_text
        })
        .to_string();
        assert!(parse_claude_usage_json(&with_model_usage, obs).is_err());

        let with_tokens = json!({
            "type": "result",
            "num_turns": 0,
            "total_cost_usd": 0.0,
            "duration_api_ms": 0,
            "usage": { "input_tokens": 5, "output_tokens": 0 },
            "result": base_text
        })
        .to_string();
        assert!(parse_claude_usage_json(&with_tokens, obs).is_err());
    }

    #[test]
    fn a_full_window_expires_at_reset_or_when_an_undated_reading_goes_stale() {
        let observed = 1000;
        let mut window = QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(3000),
            window_secs: WEEKLY_WINDOW_SECS,
        };
        assert!(!window_limited(&window, observed, observed - 1));
        assert!(window_limited(&window, observed, 2999));
        assert!(!window_limited(&window, observed, 3000));
        window.resets_at_secs = None;
        assert!(window_limited(&window, observed, observed + 900));
        assert!(!window_limited(&window, observed, observed + 901));
        window.used = BasisPoints(9999);
        assert!(!window_limited(&window, observed, observed));
    }

    #[test]
    fn only_model_limit_needs_room_in_the_all_model_windows_and_named_models() {
        use vapor_proto::{AccountId, AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let window = |used| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        };
        let mut account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(window(1_000)),
                weekly: Some(window(5_400)),
                groups: vec![QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: Some(window(10_000)),
                }],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert!(only_model_limit(&account, now));
        let usage = account.usage.as_mut().unwrap();
        // An older probe's group without model names may cover several models.
        usage.groups[0].models.clear();
        assert!(!only_model_limit(&account, now));
        let usage = account.usage.as_mut().unwrap();
        usage.groups[0].models = vec!["fable".into()];
        // The all-model weekly allowance used up limits every model.
        usage.weekly = Some(window(10_000));
        assert!(!only_model_limit(&account, now));
        let usage = account.usage.as_mut().unwrap();
        // Without the all-model windows, nothing says the other models have room.
        usage.weekly = None;
        usage.five_hour = None;
        assert!(!only_model_limit(&account, now));
        let usage = account.usage.as_mut().unwrap();
        // No model allowance used up: the limit is not a model's.
        usage.weekly = Some(window(5_400));
        usage.groups[0].weekly = Some(window(9_000));
        assert!(!only_model_limit(&account, now));
        account.provider = ProviderKind::Codex;
        assert!(!only_model_limit(&account, now));
    }

    #[test]
    fn a_login_without_a_five_hour_meter_can_still_name_a_full_model() {
        use vapor_proto::{AccountId, AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let window = |used| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        };
        let account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: None,
                weekly: Some(window(5_400)),
                groups: vec![QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: Some(window(10_000)),
                }],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert!(only_model_limit(&account, now));
        assert_eq!(limited_models(&account, None, now), ["fable"]);
    }

    #[test]
    fn only_model_limit_rejects_missing_weekly_window() {
        use vapor_proto::{AccountId, AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let window = |used| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        };
        let account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(window(1_000)),
                weekly: None,
                groups: vec![QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: Some(window(10_000)),
                }],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert!(!only_model_limit(&account, now));
    }

    #[test]
    fn only_model_limit_rejects_stale_meters_and_expired_windows() {
        use vapor_proto::{AccountId, AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let fresh_window = |used, resets_at_secs| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs,
            window_secs: 604_800,
        };
        let base_usage = UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(fresh_window(1_000, Some(now + 3_600))),
            weekly: Some(fresh_window(5_400, Some(now + 86_400))),
            groups: vec![QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(fresh_window(10_000, Some(now + 86_400))),
            }],
            earned_reset_available: false,
        };
        let mut account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(base_usage.clone()),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert!(only_model_limit(&account, now));

        // Freshness boundary: 15 minutes (900s) is accepted; 901s or future-dated is stale.
        account.usage.as_mut().unwrap().observed_at_secs = now - 900;
        assert!(only_model_limit(&account, now));
        account.usage.as_mut().unwrap().observed_at_secs = now - 901;
        assert!(!only_model_limit(&account, now));
        account.usage.as_mut().unwrap().observed_at_secs = now + 1;
        assert!(!only_model_limit(&account, now));

        // Expired five_hour or weekly reset timestamps reject the snapshot.
        account.usage = Some(base_usage.clone());
        account.usage.as_mut().unwrap().five_hour = Some(fresh_window(1_000, Some(now)));
        assert!(!only_model_limit(&account, now));
        account.usage.as_mut().unwrap().five_hour = Some(fresh_window(1_000, Some(now - 1)));
        assert!(!only_model_limit(&account, now));

        account.usage = Some(base_usage.clone());
        account.usage.as_mut().unwrap().weekly = Some(fresh_window(5_400, Some(now)));
        assert!(!only_model_limit(&account, now));
        account.usage.as_mut().unwrap().weekly = Some(fresh_window(5_400, Some(now - 1)));
        assert!(!only_model_limit(&account, now));

        // Absent resets_at_secs follows window_limited: allowed while fresh, rejected when stale.
        account.usage = Some(base_usage);
        account.usage.as_mut().unwrap().five_hour = Some(fresh_window(0, None));
        assert!(only_model_limit(&account, now));
        account.usage.as_mut().unwrap().observed_at_secs = now - 901;
        assert!(!only_model_limit(&account, now));
    }

    #[test]
    fn only_model_limit_rejects_when_every_named_model_group_is_full() {
        use vapor_proto::{AccountId, AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let window = |used, resets| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: 604_800,
        };
        let group = |name: &str, used, resets| QuotaGroup {
            name: name.into(),
            models: vec![name.into()],
            five_hour: None,
            weekly: Some(window(used, resets)),
        };
        let mut account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(window(1_000, now + 3_600)),
                weekly: Some(window(5_400, now + 86_400)),
                groups: vec![
                    group("fable", 10_000, now + 86_400),
                    group("opus", 10_000, now + 86_400),
                    group("sonnet", 10_000, now + 86_400),
                ],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert!(!only_model_limit(&account, now));

        // If one named group still has room, or its full window already reset, routing continues.
        account.usage.as_mut().unwrap().groups[2].weekly = Some(window(3_000, now + 86_400));
        assert!(only_model_limit(&account, now));

        account.usage.as_mut().unwrap().groups[2].weekly = Some(window(10_000, now));
        assert!(only_model_limit(&account, now));
    }

    #[test]
    fn a_model_limit_passes_over_harnesses_whose_meter_for_that_model_is_full() {
        // Regression: a session stopped at its Fable limit moved to another Claude login
        // whose Fable meter was also full, and sat there with its handoff unsent.
        use vapor_proto::{AccountReadiness, QuotaGroup};
        let now = 1_000_000;
        let window = |used| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        };
        let harness = |id: &str, all: u16, fable: u16| AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(window(1_000)),
                weekly: Some(window(all)),
                groups: vec![QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: Some(window(fable)),
                }],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let source = harness("claude:source", 5_300, 10_000);
        let full = harness("claude:full", 6_400, 10_000);
        let room = harness("claude:room", 9_000, 4_000);

        // The menu's name wins; without it, the source's full model meter says which model.
        assert_eq!(limited_models(&source, Some("Fable"), now), ["fable"]);
        assert_eq!(limited_models(&source, Some("Opus 5.5"), now), ["opus"]);
        assert_eq!(limited_models(&source, None, now), ["fable"]);
        // A limit on every model is not a model limit.
        let spent = harness("claude:spent", 10_000, 10_000);
        assert!(limited_models(&spent, None, now).is_empty());
        assert!(limited_models(&room, None, now).is_empty());

        let pool = [source.clone(), full.clone(), room.clone()];
        let fable = limited_models(&source, None, now);
        assert_eq!(
            model_capped(&pool, &fable, now),
            [source.id.clone(), full.id.clone()]
        );
        assert!(model_capped(&pool, &["opus".to_string()], now).is_empty());
        assert!(model_capped(&pool, &[], now).is_empty());
    }

    #[test]
    fn model_limit_windows_are_attributed_to_the_named_family() {
        let report = parse_claude_usage_json(
            &json!({ "type":"result", "num_turns":0, "total_cost_usd":0, "result":
                "Current week (sonnet): 100% used\nCurrent week (opus): 10% used"
            })
            .to_string(),
            utc_ts(2026, 11, 24, 12, 0, 0),
        )
        .unwrap();
        assert_eq!(report.fable_weekly, None);
        let mut groups: Vec<_> = report
            .snapshot
            .groups
            .iter()
            .map(|g| {
                assert_eq!(g.models.as_slice(), std::slice::from_ref(&g.name));
                (g.name.as_str(), g.weekly.as_ref().unwrap().used)
            })
            .collect();
        groups.sort_by_key(|(name, _)| *name);
        assert_eq!(
            groups,
            [("opus", BasisPoints(1000)), ("sonnet", BasisPoints::FULL)]
        );
    }

    #[test]
    fn parses_an_array_payload_with_fable() {
        let obs = utc_ts(2026, 11, 24, 12, 0, 0);
        let array_payload = json!([
            {"type": "system", "subtype": "init"},
            {
                "type": "user",
                "message": {
                    "role": "user",
                    "content": "<local-command-stdout>\u{1b}[1mCurrent session:\u{1b}[0m 42% used · resets 3pm (UTC)\nCurrent week (all models): 98% used · resets Nov 28 at 2am (UTC)\nCurrent week (fable): 15% used · resets Nov 28 at 2am (UTC)</local-command-stdout>"
                }
            },
            {
                "type": "result",
                "num_turns": 0,
                "total_cost_usd": 0.0,
                "duration_api_ms": 0,
                "modelUsage": {},
                "usage": { "input_tokens": 0, "output_tokens": 0 }
            }
        ])
        .to_string();

        let report = parse_claude_usage_json(&array_payload, obs).expect("valid array payload");
        assert_eq!(report.snapshot.observed_at_secs, obs);
        assert_eq!(
            report.snapshot.five_hour,
            Some(QuotaWindow {
                used: BasisPoints(4_200),
                resets_at_secs: Some(utc_ts(2026, 11, 24, 15, 0, 0)),
                window_secs: FIVE_HOUR_WINDOW_SECS,
            })
        );
        assert_eq!(
            report.snapshot.weekly,
            Some(QuotaWindow {
                used: BasisPoints(9_800),
                resets_at_secs: Some(utc_ts(2026, 11, 28, 2, 0, 0)),
                window_secs: WEEKLY_WINDOW_SECS,
            })
        );
        assert_eq!(
            report.fable_weekly,
            Some(QuotaWindow {
                used: BasisPoints(1_500),
                resets_at_secs: Some(utc_ts(2026, 11, 28, 2, 0, 0)),
                window_secs: WEEKLY_WINDOW_SECS,
            })
        );
        // Only claude.ai shows a free reset of the week.
        assert!(!report.snapshot.earned_reset_available);
    }

    #[test]
    fn a_failed_reading_leaves_out_what_the_client_printed() {
        let name = "you@example.com";
        for printed in [
            json!({"type": "result", "result": format!("No usage data for {name}")}),
            json!({"num_turns": name}),
            json!({"num_turns": 0, "total_cost_usd": name}),
            json!({"num_turns": 0, "duration_api_ms": name}),
            json!({"num_turns": 0, "total_tokens": name}),
            json!({"num_turns": 0, "usage": {name: 1}}),
            json!({"num_turns": 0, "usage": {"cache": {name: 1}}}),
            json!(name),
            json!([name]),
        ] {
            let why = parse_claude_usage_json(&printed.to_string(), 1_800_000_000).unwrap_err();
            assert!(!why.contains(name), "{why}");
        }
        assert!(
            !parse_claude_usage_json(name, 1_800_000_000)
                .unwrap_err()
                .contains(name)
        );
    }

    #[test]
    fn limit_reset_offered_reads_growthbook_flag_safely() {
        let dir = PrivateTempDir::create().expect("temp dir");
        assert_eq!(limit_reset_offered(dir.path()), Some(false));

        let claude_json = dir.path().join(".claude.json");
        fs::write(
            &claude_json,
            r#"{"cachedGrowthBookFeatures":{"tengu_cedar_ember":{"enabled":false}}}"#,
        )
        .expect("write false");
        assert_eq!(limit_reset_offered(dir.path()), Some(false));

        fs::write(
            &claude_json,
            r#"{"cachedGrowthBookFeatures":{"tengu_cedar_ember":{"enabled":true}}}"#,
        )
        .expect("write true");
        assert_eq!(limit_reset_offered(dir.path()), Some(true));
    }

    #[cfg(unix)]
    #[test]
    fn probe_claude_usage_sync_invokes_mock_binary_with_strict_flags_and_env() {
        let fixture_dir = PrivateTempDir::create().expect("fixture dir");
        let config_dir = fixture_dir.path().join("cfg");
        fs::create_dir_all(config_dir.join("projects")).expect("create config dir");
        fs::write(
            config_dir.join(".claude.json"),
            r#"{"cachedGrowthBookFeatures":{"tengu_cedar_ember":{"enabled":true}}}"#,
        )
        .expect("write .claude.json");

        let mock_bin = fixture_dir.path().join("mock-claude.sh");
        let script = r#"#!/bin/sh
set -eu
if [ "${TZ:-}" != "UTC" ]; then
  echo "bad TZ=${TZ:-}" >&2
  exit 11
fi
if [ -z "${CLAUDE_CONFIG_DIR:-}" ]; then
  echo "missing CLAUDE_CONFIG_DIR" >&2
  exit 12
fi
if [ "$#" -ne 22 ]; then
  echo "unexpected argc=$#" >&2
  exit 13
fi
# Searching the conversations is what makes the client slow.
if [ "$(uname)" = "Darwin" ] && ls "$CLAUDE_CONFIG_DIR/projects" >/dev/null 2>&1; then
  echo "found the conversations" >&2
  exit 14
fi
# Verify key safety flags are present in order.
[ "$1" = "--setting-sources" ]
[ "$2" = "" ]
[ "$3" = "--safe-mode" ]
[ "$4" = "--restricted" ]
[ "$5" = "--tools" ]
[ "$6" = "" ]
[ "$7" = "--disallowedTools" ]
[ "$8" = "mcp__*" ]
[ "$9" = "--strict-mcp-config" ]
[ "${10}" = "--mcp-config" ]
[ "${11}" = '{"mcpServers":{}}' ]
[ "${12}" = "--settings" ]
[ "${13}" = '{"disableAllHooks":true}' ]
[ "${14}" = "--prompt-suggestions" ]
[ "${15}" = "false" ]
[ "${16}" = "--no-session-persistence" ]
[ "${17}" = "--output-format" ]
[ "${18}" = "json" ]
[ "${19}" = "--max-turns" ]
[ "${20}" = "0" ]
[ "${21}" = "-p" ]
[ "${22}" = "/usage" ]

printf '%s\n' '{"type":"result","num_turns":0,"total_cost_usd":0,"duration_api_ms":0,"modelUsage":{},"usage":{"input_tokens":0,"output_tokens":0},"result":"Current session: 25% used · resets 3pm (UTC)\nCurrent week (all models): 99% used · resets Nov 28 at 2am (UTC)\nCurrent week (sonnet): 30% used · resets Nov 28 at 2am (UTC)"}'
"#;
        vapor_test_support::write_executable(&mock_bin, script, 0o755);

        let obs = utc_ts(2026, 11, 24, 12, 0, 0);
        let report = probe_claude_usage_sync(
            mock_bin.to_str().expect("utf8 path"),
            Some(&config_dir),
            obs,
            Duration::from_secs(5),
        )
        .expect("probe should succeed");

        assert_eq!(report.five_hour_limit_reset_offered, Some(true));
        assert!(!report.snapshot.earned_reset_available);
        assert_eq!(
            report.snapshot.five_hour.as_ref().map(|w| w.used),
            Some(BasisPoints(2_500))
        );
        assert_eq!(
            report.snapshot.weekly.as_ref().map(|w| w.used),
            Some(BasisPoints(9_900))
        );
        assert_eq!(report.fable_weekly, None);
        assert_eq!(report.snapshot.groups[0].name, "sonnet");
        assert_eq!(
            report.snapshot.groups[0].weekly.as_ref().unwrap().used,
            BasisPoints(3_000)
        );
    }

    /// Every login waits for the pass, so a client that leaves a helper behind with its output
    /// open mustn't hold it.
    #[test]
    #[ignore = "waits for the probe deadline with an open pipe (scripts/long-tests.sh)"]
    fn a_probe_ends_although_a_helper_keeps_the_output_open() {
        let dir = test_dir();
        let client = dir.join("claude");
        vapor_test_support::write_executable(
            &client,
            r#"#!/bin/sh
cd "$CLAUDE_CONFIG_DIR" || exit 2
(
    tries=0
    while [ ! -f returned ] && [ "$tries" -lt 500 ]; do
        tries=$((tries + 1))
        sleep 0.01
    done
    if [ -f returned ]; then echo after; else echo before; fi > ended
) &
"#,
            0o755,
        );
        let why = probe_claude_usage_sync(
            client.to_str().unwrap(),
            Some(&dir),
            1_800_000_000,
            Duration::from_millis(500),
        )
        .unwrap_err();
        fs::write(dir.join("returned"), "").unwrap();
        let started = std::time::Instant::now();
        let helper = loop {
            if let Ok(ended) = fs::read_to_string(dir.join("ended"))
                && !ended.is_empty()
            {
                break ended;
            }
            assert!(started.elapsed().as_secs() < 10, "the helper didn't run");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(helper, "after\n");
        assert_eq!(why, "Claude Code took more than 0 seconds");
    }

    proptest! {
        #[test]
        fn parse_claude_usage_json_never_panics_and_bounds_used_bps(
            raw in ".*",
            obs in any::<u64>(),
        ) {
            if let Ok(report) = parse_claude_usage_json(&raw, obs) {
                if let Some(SummaryWindows::SessionAndWeek) = report.summary_windows {
                    for meter in [&report.snapshot.five_hour, &report.snapshot.weekly] {
                        prop_assert!(meter.as_ref().and_then(|w| w.resets_at_secs).is_some_and(|r| r > obs));
                    }
                }
                if let Some(SummaryWindows::WeeklyOnly(reset)) = report.summary_windows {
                    prop_assert!(reset > obs);
                    prop_assert!(report.snapshot.five_hour.is_none());
                    prop_assert_eq!(report.snapshot.weekly.as_ref().and_then(|w| w.resets_at_secs), Some(reset));
                    prop_assert_eq!(report.fable_weekly.as_ref().and_then(|w| w.resets_at_secs), Some(reset));
                }
                if let Some(w) = report.snapshot.five_hour {
                    prop_assert!(w.used.0 <= 10_000);
                }
                if let Some(w) = report.snapshot.weekly {
                    prop_assert!(w.used.0 <= 10_000);
                }
                for group in report.snapshot.groups {
                    prop_assert_eq!(group.models.as_slice(), std::slice::from_ref(&group.name));
                    prop_assert!(group.weekly.is_some_and(|w| w.used <= BasisPoints::FULL));
                }
                if let Some(w) = report.fable_weekly {
                    prop_assert!(w.used.0 <= 10_000);
                }
            }
        }

        #[test]
        fn parse_utc_reset_label_never_panics_and_respects_span(
            label in ".*",
            obs in any::<u64>(),
            span in 0u64..=(30 * 86_400),
        ) {
            if let Some(ts) = parse_utc_reset_label(&label, obs, span) {
                prop_assert!(ts >= obs);
                prop_assert!(ts.saturating_sub(obs) <= span.saturating_add(RESET_WINDOW_SLACK_SECS));
            }
        }
    }
}
