// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Native Codex `app-server` stdio JSON-RPC usage prober and idempotent earned-reset claimer.

pub(crate) mod isolated;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_core::order::{Claims, pays};
use vapor_proto::{
    BasisPoints, ClaimResetReason, ClaimResetStatus, ProviderKind, QuotaWindow, UsageSnapshot,
};

use crate::reset_eligibility::{KEEP_RESET_REASON, MAX_READING_AGE_SECS, ResetEligibility};

/// Ask ChatGPT about the subscription even when the profile uses another model
/// provider. Codex must use the profile's own credential store for that login.
pub const CODEX_PROFILE_PINS: [&str; 6] = [
    "-c",
    "model_provider=\"openai\"",
    "-c",
    "forced_login_method=\"chatgpt\"",
    "-c",
    "chatgpt_base_url=\"https://chatgpt.com/backend-api/\"",
];

fn profile_command(bin: &str, settings: &[&str]) -> Result<Command, String> {
    let mut args = Vec::from(CODEX_PROFILE_PINS.map(String::from));
    args.extend(
        settings
            .iter()
            .flat_map(|&value| ["-c", value])
            .map(String::from),
    );
    crate::codex_options::helper(Path::new(bin), &mut args)?;
    let mut cmd = Command::new(bin);
    cmd.args(args);
    Ok(cmd)
}

const DEFAULT_FIVE_HOUR_SECS: u64 = 18_000;
const DEFAULT_WEEKLY_SECS: u64 = 604_800;
const DAY_SECS: u64 = 86_400;
const STALE_LOCK_AGE: Duration = Duration::from_secs(120);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const MAX_LOCK_WAIT: Duration = Duration::from_secs(5);

static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

/// An available Codex earned-reset credit returned by `account/rateLimits/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexResetCredit {
    pub credit_id: String,
    pub expires_at_secs: Option<u64>,
}

/// Parsed quota and earned-reset credit reading from Codex `account/rateLimits/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexRateLimitsReading {
    pub account_id: Option<String>,
    pub email: Option<String>,
    /// Confirmed native login at both ends of this read. Never serialized.
    #[serde(skip)]
    pub verified_chatgpt: bool,
    /// [missions.reserve] A complete native meter with no paid credit balance.
    /// It is usable only together with verified_chatgpt on this same probe.
    #[serde(skip)]
    pub included_only: bool,
    #[serde(default)]
    pub plan: Option<String>,
    pub ordinary_usage_allowed: bool,
    /// Included usage has stopped, even when paid credits can keep a turn running.
    pub rate_limit_reached: bool,
    pub usage: UsageSnapshot,
    pub available_credits: Vec<CodexResetCredit>,
}

/// Result of an idempotent native Codex earned-reset claim attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexClaimOutcome {
    pub status: ClaimResetStatus,
    pub reason: Option<String>,
    pub reason_code: Option<ClaimResetReason>,
    pub updated_usage: Option<UsageSnapshot>,
    pub idempotency_key: Option<String>,
}

/// Parses the JSON `result` object from Codex `account/rateLimits/read`.
pub fn parse_rate_limits_response(
    val: &Value,
    observed_at_secs: u64,
) -> Result<CodexRateLimitsReading, String> {
    if !val.is_object() {
        return Err("rate limits response must be a JSON object".to_string());
    }

    let account_id = non_empty_str(val.get("accountId"))
        .or_else(|| non_empty_str(val.get("account_id")))
        .map(str::to_string);
    let email = non_empty_str(val.get("email")).map(str::to_string);

    let bucket = val
        .get("rateLimitsByLimitId")
        .and_then(|m| m.get("codex"))
        .filter(|v| v.is_object())
        .or_else(|| val.get("rateLimits").filter(|v| v.is_object()));

    let reported_limit = val
        .get("rateLimitReachedType")
        .or_else(|| bucket.and_then(|b| b.get("rateLimitReachedType")))
        .and_then(Value::as_str)
        .is_some_and(|s| s == "rate_limit_reached");

    let ordinary_usage_allowed = val
        .get("ordinaryUsageAllowed")
        .and_then(Value::as_bool)
        .or_else(|| {
            bucket
                .and_then(|b| b.get("allowed"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(!reported_limit);
    let rate_limit_reached = reported_limit || !ordinary_usage_allowed;

    let (five_hour, weekly) = bucket.map(parse_quota_pair).unwrap_or_default();

    let resets = &val["rateLimitResetCredits"];
    let available_credits = parse_available_credits(&resets["credits"], observed_at_secs);
    // Codex can return just the count when the details fail to load. A claim still needs
    // a credit ID, and a list that did load takes precedence over the count.
    let count_only =
        resets["credits"].is_null() && resets["availableCount"].as_u64().is_some_and(|n| n > 0);
    let earned_reset_available =
        rate_limit_reached && (count_only || !available_credits.is_empty());

    let groups = val
        .get("rateLimitsByLimitId")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.iter())
        .filter(|(id, _)| id.as_str() != "codex")
        .filter_map(|(id, b)| {
            let (primary, secondary) = parse_quota_pair(b);
            if primary.is_none() && secondary.is_none() {
                return None;
            }
            Some(vapor_proto::QuotaGroup {
                name: id.clone(),
                models: Vec::new(),
                five_hour: primary,
                weekly: secondary,
            })
        })
        .collect();
    let usage = UsageSnapshot {
        observed_at_secs,
        five_hour,
        weekly,
        groups,
        earned_reset_available,
    };

    Ok(CodexRateLimitsReading {
        verified_chatgpt: false,
        included_only: complete_summary_meter(val, observed_at_secs).is_ok(),
        account_id,
        email,
        plan: bucket
            .and_then(|b| non_empty_str(b.get("planType")))
            .map(str::to_owned),
        ordinary_usage_allowed,
        rate_limit_reached,
        usage,
        available_credits,
    })
}

fn parse_quota_pair(bucket: &Value) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let primary = bucket
        .get("primary")
        .and_then(|w| parse_quota_window(w, DEFAULT_FIVE_HOUR_SECS));
    let secondary = bucket
        .get("secondary")
        .and_then(|w| parse_quota_window(w, DEFAULT_WEEKLY_SECS));
    if secondary.is_none()
        && primary
            .as_ref()
            .is_some_and(|w| w.window_secs == DEFAULT_WEEKLY_SECS)
    {
        (None, primary)
    } else {
        (primary, secondary)
    }
}

fn parse_quota_window(val: &Value, default_window_secs: u64) -> Option<QuotaWindow> {
    let obj = val.as_object()?;
    let used_pct = obj.get("usedPercent").and_then(Value::as_f64)?;
    let used = percent_to_basis_points(used_pct);
    let resets_at_secs = obj.get("resetsAt").and_then(value_to_u64);
    let window_secs = obj
        .get("windowDurationMins")
        .and_then(value_to_u64)
        .filter(|&mins| mins > 0)
        .map(|mins| mins.saturating_mul(60))
        .unwrap_or(default_window_secs);

    Some(QuotaWindow {
        used,
        resets_at_secs,
        window_secs,
    })
}

fn percent_to_basis_points(pct: f64) -> BasisPoints {
    if !pct.is_finite() || pct <= 0.0 {
        return BasisPoints::ZERO;
    }
    let clamped = pct.clamp(0.0, 100.0);
    let bps = (clamped * 100.0).round() as u16;
    BasisPoints(bps.min(BasisPoints::FULL.0))
}

fn parse_available_credits(val: &Value, observed_at_secs: u64) -> Vec<CodexResetCredit> {
    let Some(credits_arr) = val.as_array() else {
        return Vec::new();
    };

    let mut credits = Vec::new();
    for entry in credits_arr {
        let status = entry.get("status").and_then(Value::as_str);
        let reset_type = entry.get("resetType").and_then(Value::as_str);
        if status != Some("available") || reset_type != Some("codexRateLimits") {
            continue;
        }

        let Some(credit_id) = non_empty_str(entry.get("creditId"))
            .or_else(|| non_empty_str(entry.get("id")))
            .map(str::to_string)
        else {
            continue;
        };

        let expires_at_secs = entry.get("expiresAt").and_then(value_to_u64);
        if let Some(exp) = expires_at_secs
            && exp <= observed_at_secs
        {
            continue;
        }

        credits.push(CodexResetCredit {
            credit_id,
            expires_at_secs,
        });
    }

    credits.sort_by(|a, b| match (a.expires_at_secs, b.expires_at_secs) {
        (Some(ea), Some(eb)) => ea.cmp(&eb).then_with(|| a.credit_id.cmp(&b.credit_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.credit_id.cmp(&b.credit_id),
    });

    credits
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn value_to_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        return Some(u);
    }
    if let Some(i) = val.as_i64() {
        return u64::try_from(i).ok();
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f >= 0.0
        && f <= u64::MAX as f64
    {
        return Some(f as u64);
    }
    None
}

/// Probes Codex account quota and available earned-reset credits synchronously
/// via `codex app-server --listen stdio://`.
pub fn probe_codex_usage_sync(
    codex_bin: &str,
    config_dir: Option<&Path>,
    observed_at_secs: u64,
    timeout: Duration,
) -> Result<CodexRateLimitsReading, String> {
    let deadline = Instant::now() + timeout;
    let mut cmd = profile_command(codex_bin, &[])?;
    // Match discovery's working directory where it exists. Older rows can name
    // a folder the client has yet to create.
    if let Some(dir) = config_dir.filter(|dir| dir.is_dir()) {
        cmd.current_dir(dir);
    }
    let client = AppServerClient::launch(cmd, config_dir, deadline)?;
    match read_usage(client, observed_at_secs, deadline, false) {
        // Only the profile's own settings can confirm sign-out. A lost reply
        // here is no evidence. Both reads share one deadline.
        Err(why) if why == SIGNED_OUT => {
            let native = AppServerClient::spawn(codex_bin, config_dir, deadline, config_dir)?;
            read_usage(native, observed_at_secs, deadline, false)
        }
        result => result,
    }
}

/// Summary admission requires a complete, explicitly dated native meter.
/// The ordinary UI can still display a partial provider report.
pub fn probe_codex_summary_usage(
    bin: &str,
    profile: &Path,
    now: u64,
) -> Result<CodexRateLimitsReading, String> {
    isolated::meter(bin, profile, now)
}

fn complete_summary_meter(report: &Value, now: u64) -> Result<(), &'static str> {
    const INCOMPLETE: &str = "Incomplete Codex summary meter";
    let bucket = report
        .pointer("/rateLimitsByLimitId/codex")
        .or_else(|| report.get("rateLimits"))
        .ok_or(INCOMPLETE)?;
    let meters = [report, bucket, &report["rateLimits"]];
    let allowed = |meter: &Value| {
        meter.get("ordinaryUsageAllowed").is_none_or(|v| v == true)
            && meter.get("allowed").is_none_or(|v| v == true)
            && meter["rateLimitReachedType"].is_null()
    };
    let dated = |key: &str, minutes| {
        let w = &bucket[key];
        w["windowDurationMins"].as_u64() == Some(minutes)
            && w["usedPercent"]
                .as_f64()
                .is_some_and(|n| (0.0..=100.0).contains(&n))
            && w["resetsAt"]
                .as_u64()
                .is_some_and(|end| end > now && end.saturating_sub(now) <= minutes * 60)
    };
    let complete = (dated("primary", 10080) && bucket["secondary"].is_null())
        || (dated("primary", 300) && dated("secondary", 10080));
    if !complete || !meters.into_iter().all(allowed) {
        return Err(INCOMPLETE);
    }
    // Only included subscription usage. A positive or ambiguous cash
    // balance on either representation of the Codex meter disqualifies it,
    // even when the selected bucket currently shows quota headroom.
    // Check it last, so that a reached limit or an incomplete report comes first.
    let included = |meter: &Value| {
        let credits = &meter["credits"];
        let empty = |s: &str| {
            s == "0"
                || s.strip_prefix("0.").is_some_and(|fraction| {
                    !fraction.is_empty() && fraction.bytes().all(|b| b == b'0')
                })
        };
        credits.is_null()
            || (credits["hasCredits"] == false
                && credits["unlimited"] == false
                && (credits["balance"].is_null() || credits["balance"].as_str().is_some_and(empty)))
    };
    if !meters.into_iter().all(included) {
        return Err(PAID_CREDITS);
    }
    Ok(())
}

/// Lists the models offered to this signed-in Codex profile. Both identity reads
/// share the handshake and deadline with every page of the model list.
pub(crate) fn mission_models(
    bin: &str,
    dir: &Path,
    cwd: &Path,
    deadline: Instant,
) -> Result<Vec<Value>, String> {
    let client = AppServerClient::spawn(bin, Some(dir), deadline, Some(cwd))?;
    listed_models(client, deadline)
}

fn listed_models(mut client: AppServerClient, deadline: Instant) -> Result<Vec<Value>, String> {
    let identity = |client: &mut AppServerClient| {
        let reply = client.call("account/read", json!({"refreshToken":false}), deadline)?;
        let account = parse_account_identity(&reply);
        if account.account_type.as_deref() != Some("chatgpt")
            || (account.account_id.is_none() && account.email.is_none())
        {
            return Err("Sign in to the enrolled Codex subscription profile".to_string());
        }
        Ok::<_, String>(account)
    };
    let before = identity(&mut client)?;
    let mut models = Vec::new();
    let mut cursor = None::<String>;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let page = client.call(
            "model/list",
            json!({"cursor":cursor,"limit":100,"includeHidden":false}),
            deadline,
        )?;
        let rows = page["data"]
            .as_array()
            .filter(|rows| rows.len() <= 100)
            .ok_or("Invalid Codex model page")?;
        models.extend(rows.iter().cloned());
        match &page["nextCursor"] {
            Value::Null => {
                verify_account_stable(&before, &identity(&mut client)?)?;
                return Ok(models);
            }
            Value::String(s) if !s.is_empty() && s.len() <= 256 && seen.insert(s.clone()) => {
                cursor = Some(s.clone())
            }
            _ => return Err("Invalid Codex model cursor".into()),
        }
    }
    Err("Codex model catalog exceeded eight pages".into())
}

/// Qualifies a wrapped child's actual native configuration, including project-local options.
/// This call is read-only and never redeems credits.
pub fn probe_codex_child_usage(
    bin: &str,
    profile: &Path,
    cwd: &Path,
    now: u64,
) -> Result<CodexRateLimitsReading, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    read_usage(
        AppServerClient::spawn(bin, Some(profile), deadline, Some(cwd))?,
        now,
        deadline,
        false,
    )
}

fn read_usage(
    mut client: AppServerClient,
    observed_at_secs: u64,
    deadline: Instant,
    summary: bool,
) -> Result<CodexRateLimitsReading, String> {
    read_usage_on(&mut client, observed_at_secs, deadline, summary)
}

fn read_usage_on(
    client: &mut AppServerClient,
    observed_at_secs: u64,
    deadline: Instant,
    summary: bool,
) -> Result<CodexRateLimitsReading, String> {
    let before_val = client.call("account/read", json!({ "refreshToken": false }), deadline)?;
    if before_val["account"].is_null() && before_val["requiresOpenaiAuth"] == true {
        return Err(SIGNED_OUT.into());
    }
    let before = parse_account_identity(&before_val);
    verify_chatgpt_account(&before)?;

    let limits_val = client.call("account/rateLimits/read", json!({}), deadline)?;
    if summary {
        complete_summary_meter(&limits_val, observed_at_secs)?;
    }
    let mut reading = parse_rate_limits_response(&limits_val, observed_at_secs)?;

    let after_val = client.call("account/read", json!({ "refreshToken": false }), deadline)?;
    let after = parse_account_identity(&after_val);
    verify_chatgpt_account(&after)?;
    verify_account_stable(&before, &after)?;

    if before
        .account_id
        .as_ref()
        .zip(reading.account_id.as_ref())
        .is_some_and(|(a, b)| a != b)
        || before
            .email
            .as_ref()
            .zip(reading.email.as_ref())
            .is_some_and(|(a, b)| !a.eq_ignore_ascii_case(b))
    {
        return Err("Codex quota subject differs from signed-in account".into());
    }
    let before_plan = before_val
        .pointer("/account/planType")
        .and_then(Value::as_str);
    let after_plan = after_val
        .pointer("/account/planType")
        .and_then(Value::as_str);
    reading.verified_chatgpt = before.account_type.as_deref() == Some("chatgpt")
        && after.account_type.as_deref() == Some("chatgpt")
        && before_plan == after_plan
        && !before_plan
            .zip(reading.plan.as_deref())
            .is_some_and(|(a, b)| a != b);
    if reading.plan.is_none() {
        reading.plan = before_val
            .pointer("/account/planType")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if reading.account_id.is_none() {
        reading.account_id = before.account_id;
    }
    if reading.email.is_none() {
        reading.email = before.email;
    }

    Ok(reading)
}

#[derive(Clone)]
pub struct OnboardingLogin {
    pub email: String,
    pub plan: Option<String>,
    pub identity: Option<String>,
}

/// Read the effective login without opening its credential store. When comparing
/// multiple local profiles, derive the comparison key from the same native method
/// sequence. A missing rate limit or changed account can never establish an alias.
///
/// `Ok(None)` means the helper answered and reported no usable login. An error
/// reply counts as such an answer. `Err` means the helper did not start, or
/// gave no reply before the deadline or before it exited, which says nothing
/// about the login.
pub fn onboarding_login(
    bin: &str,
    profile: &Path,
    compare: bool,
    timeout: Duration,
) -> Result<Option<OnboardingLogin>, String> {
    let deadline = Instant::now() + timeout;
    // Respect the profile's credential-store setting and provider configuration.
    let mut client = match AppServerClient::spawn(bin, Some(profile), deadline, Some(profile)) {
        Ok(client) => client,
        Err(error) => return answered(error).map(|()| None),
    };
    let get = |client: &mut AppServerClient| {
        client.call("account/read", json!({"refreshToken":false}), deadline)
    };
    let first = match get(&mut client) {
        Ok(first) => first,
        Err(error) => return answered(error).map(|()| None),
    };
    let Some((a, email)) = chatgpt_login(&first) else {
        return Ok(None);
    };
    let key = if compare {
        let revision = client.auth_revision;
        let limits = client
            .call("account/rateLimits/read", json!({}), deadline)
            .ok();
        let last = match get(&mut client) {
            Ok(last) => last,
            Err(error) => return answered(error).map(|()| None),
        };
        if last.get("account") != Some(a) {
            return Ok(None);
        }
        if let (Some(id), Some(meter)) = (
            a.get("accountId").and_then(Value::as_str),
            limits
                .as_ref()
                .and_then(|v| v.get("accountId"))
                .and_then(Value::as_str),
        ) && id != meter
        {
            return Ok(None);
        }
        // Native startup can announce an account update between two identical
        // reads. The second read confirms the displayed subject. Only a quiet
        // interval can bind that subject to the payer from the intervening meter.
        limits
            .as_ref()
            .filter(|_| revision == client.auth_revision)
            .and_then(|limits| {
                let account_id = limits.get("accountId")?.as_str()?;
                if account_id.is_empty() || account_id.len() > 512 {
                    return None;
                }
                Some(onboarding_key(
                    account_id,
                    email,
                    a.get("workspaceName").and_then(Value::as_str),
                ))
            })
    } else {
        None
    };
    let plan = a
        .get("planType")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 60
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_. ".contains(&b))
        })
        .map(str::to_owned);
    Ok(Some(OnboardingLogin {
        email: email.to_owned(),
        plan,
        identity: key,
    }))
}

/// Starts the error for a request the helper answered with a JSON-RPC error.
const REFUSAL: &str = "codex app-server `";

/// The error, and the words for it, when nobody is signed in to this profile.
pub const SIGNED_OUT: &str = "Codex is signed out";

/// The error for a login that could spend paid credits. Its usage report is complete and
/// shows no reached limit.
pub(crate) const PAID_CREDITS: &str = "Codex could spend paid credits";

/// Sorts a failed request: `Ok` when the helper refused it, `Err` when no reply came.
fn answered(error: String) -> Result<(), String> {
    if error.starts_with(REFUSAL) {
        Ok(())
    } else {
        Err(error)
    }
}

/// What a log or a screen may say when there is no reading. The error itself can repeat what
/// the client said, and that can name the person.
pub fn no_reading(error: &str) -> &str {
    if error.starts_with(crate::codex_options::REFUSED) {
        return error;
    }
    [
        ("failed to spawn", "Codex didn't start"),
        ("timed out", "Codex took too long to answer"),
        (REFUSAL, "Codex refused to show its limits"),
        (SIGNED_OUT, SIGNED_OUT),
        ("codex app-server closed", "Codex stopped too early"),
    ]
    .into_iter()
    .find_map(|(start, words)| error.starts_with(start).then_some(words))
    .unwrap_or("Codex showed no limits")
}

fn chatgpt_login(reply: &Value) -> Option<(&Value, &str)> {
    let a = reply.get("account")?;
    if a.get("type")?.as_str()? != "chatgpt" {
        return None;
    }
    let email = a.get("email")?.as_str()?.trim();
    (email.len() <= 254
        && email.contains('@')
        && !email.chars().any(|c| c.is_control() || c.is_whitespace()))
    .then_some((a, email))
}

fn onboarding_key(account_id: &str, email: &str, workspace: Option<&str>) -> String {
    let signature = json!(["chatgpt", email.to_lowercase(), workspace]).to_string();
    let wire = json!([account_id, signature]).to_string();
    format!("{:x}", Sha256::digest(wire.as_bytes()))
}

/// The least time between a journaled claim and an automatic one.
pub const AUTO_CLAIM_COOLDOWN_SECS: u64 = 6 * 3_600;

/// The first time the journal allows an automatic claim, or zero with no prior attempt.
/// An uncertain attempt blocks claims for a week. A confirmed reset also protects the
/// window it opened, even when the ordinary cooldown has ended.
pub fn automatic_claim_after(journal_path: &Path, account_id: &str) -> Result<u64, String> {
    let journal = ResetJournal::load(journal_path)?;
    let cooldown = journal
        .entries
        .iter()
        .filter(|entry| entry.account_id == account_id)
        .map(|entry| {
            entry.unresolved_until().unwrap_or_else(|| {
                entry
                    .updated_at_secs
                    .saturating_add(AUTO_CLAIM_COOLDOWN_SECS)
            })
        })
        .max()
        .unwrap_or(0);
    Ok(cooldown.max(journal.spent_until(account_id)))
}

/// Never spend automatically when the journal cannot be read.
pub fn automatic_claim_blocked(journal_path: &Path, account_id: &str, now_secs: u64) -> bool {
    !automatic_claim_after(journal_path, account_id).is_ok_and(|at| at <= now_secs)
}

/// Who asks for a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRequester {
    /// A person, with `vapor harness claim-reset`.
    Person,
    /// A session or the daemon, with no person asking.
    Unattended,
}

/// Why an unattended claim for `account_id` redeemed nothing: a credit was spent on its
/// window before it reset. It names the command a person runs to redeem another, for a
/// caller that shows the daemon's reason as it is.
pub fn already_spent_on_this_window(account_id: &str) -> String {
    format!(
        "an earned reset was redeemed for this limit window already; to redeem another, run \
         `vapor harness claim-reset {account_id}` in your own terminal, outside a session"
    )
}

/// The furthest ahead of the re-read a reset time from the provider is believed: a weekly
/// window's length and an hour, so a weekly window the reset restarts is kept.
pub const RESTORED_UNTIL_MAX_SECS: u64 = 7 * 86_400 + 3_600;

/// When the window a confirmed reset opened ends, from the provider's reading right after
/// the reset (`verified`): the reset time of the window the limit was on in `before`, and
/// when that is not known, the earlier of the two windows' reset times. A time that is not
/// after `now_secs`, or is more than [`RESTORED_UNTIL_MAX_SECS`] after it, is not used: the
/// guard then falls back to [`AUTO_CLAIM_COOLDOWN_SECS`].
fn restored_until(before: &UsageSnapshot, verified: &UsageSnapshot, now_secs: u64) -> Option<u64> {
    let full = |window: Option<&QuotaWindow>| window.is_some_and(|w| w.used >= BasisPoints::FULL);
    let reset = |window: Option<&QuotaWindow>| window.and_then(|w| w.resets_at_secs);
    let (five_hour, weekly) = (verified.five_hour.as_ref(), verified.weekly.as_ref());
    let until = match (
        full(before.five_hour.as_ref()),
        full(before.weekly.as_ref()),
    ) {
        (true, false) => reset(five_hour),
        (false, true) => reset(weekly),
        _ => None,
    }
    .or_else(|| reset(five_hour).into_iter().chain(reset(weekly)).min())?;
    (until > now_secs && until - now_secs <= RESTORED_UNTIL_MAX_SECS).then_some(until)
}

/// Claims an earned reset credit for a rate-limited Codex account using an
/// exclusive lock file and durable pre-consume idempotency journal. An unattended claim
/// redeems nothing while a credit spent earlier on this account's window has not reset.
/// On the last day of a credit no limit has to be full, because it would be lost.
pub fn claim_codex_reset_sync(
    codex_bin: &str,
    config_dir: Option<&Path>,
    account_id: &str,
    journal_path: &Path,
    observed_at_secs: u64,
    timeout: Duration,
    requester: ClaimRequester,
) -> Result<CodexClaimOutcome, String> {
    let started = Instant::now();
    let deadline = started + timeout;
    let _lock = JournalLockGuard::acquire(journal_path, deadline)?;
    let mut journal = ResetJournal::load(journal_path)?;
    // A session can ask between probes. Another caller can lose its reply
    // while we wait for the lock, so check the journal again here.
    if requester == ClaimRequester::Unattended
        && journal.entries.iter().any(|entry| {
            entry.account_id == account_id
                && entry
                    .unresolved_until()
                    .is_some_and(|until| observed_at_secs < until)
        })
    {
        return Ok(CodexClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some(
                "Vapor couldn't verify the previous reset. Check Codex usage before claiming again."
                    .into(),
            ),
            reason_code: None,
            updated_usage: None,
            idempotency_key: None,
        });
    }
    if requester == ClaimRequester::Unattended
        && journal.spent_on_open_window(account_id, observed_at_secs)
    {
        return Ok(CodexClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some(already_spent_on_this_window(account_id)),
            reason_code: Some(ClaimResetReason::SpentOnThisWindow),
            updated_usage: None,
            idempotency_key: None,
        });
    }

    let cmd = profile_command(codex_bin, &[])?;
    let mut client = AppServerClient::launch(cmd, config_dir, deadline)?;

    let reading = read_usage_on(&mut client, observed_at_secs, deadline, false)?;
    if !reading.verified_chatgpt || (reading.account_id.is_none() && reading.email.is_none()) {
        return Err("Verify the Codex subscription sign-in before redeeming a reset.".into());
    }

    let usage_is_open = reading.ordinary_usage_allowed;
    let pending = journal.entries.iter().rev().find(|entry| {
        entry.account_id == account_id
            && entry.status == "pending"
            && observed_at_secs.saturating_sub(entry.updated_at_secs) < DEFAULT_WEEKLY_SECS
    });
    let credit = match pending {
        Some(entry) => reading
            .available_credits
            .iter()
            .find(|credit| credit.credit_id == entry.credit_id),
        None => reading.available_credits.first(),
    };
    if pending.is_some() && credit.is_none() {
        return Ok(CodexClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some("A previous reset could have been redeemed. Check Codex Usage before spending another.".into()),
            reason_code: None,
            updated_usage: Some(reading.usage),
            idempotency_key: None,
        });
    }
    let Some(credit) = credit else {
        let (status, reason) = if reading.usage.earned_reset_available {
            (
                ClaimResetStatus::NotClaimed,
                "Codex reported a free reset without its details. Refresh usage.",
            )
        } else {
            (ClaimResetStatus::NotOffered, "no reset credit available")
        };
        return Ok(CodexClaimOutcome {
            status,
            reason: Some(reason.into()),
            reason_code: None,
            updated_usage: Some(reading.usage),
            idempotency_key: None,
        });
    };

    let now = observed_at_secs.saturating_add(started.elapsed().as_secs());
    let ends = credit.expires_at_secs;
    let eligible_until = if ends.is_some_and(|at| at <= now.saturating_add(DAY_SECS)) {
        observed_at_secs.saturating_add(MAX_READING_AGE_SECS)
    } else if usage_is_open {
        0
    } else {
        ResetEligibility::from_native(&reading.usage, now).included_until()
    };
    // A session can ask between daemon probes, so its own reading decides.
    let pays = crate::at_limit::week(&reading.usage)
        .is_some_and(|week| pays(ProviderKind::Codex, week, Claims::Asked, ends, 1, now));
    let keep = if eligible_until <= now {
        Some(KEEP_RESET_REASON)
    } else if requester == ClaimRequester::Unattended && !pays {
        Some("Too little would come back. Vapor kept the free reset.")
    } else {
        None
    };
    if let Some(reason) = keep {
        return Ok(CodexClaimOutcome {
            status: ClaimResetStatus::NotClaimed,
            reason: Some(reason.into()),
            reason_code: None,
            updated_usage: Some(reading.usage),
            idempotency_key: None,
        });
    }

    let had_pending = pending.is_some();
    let credit_id = credit.credit_id.clone();
    let idempotency_key = journal.upsert_pending(account_id, &credit_id, observed_at_secs);
    journal.save_atomic(journal_path)?;

    let consume_deadline =
        deadline.min(started + Duration::from_secs(eligible_until - observed_at_secs));
    if Instant::now() >= consume_deadline {
        if !had_pending {
            journal
                .entries
                .retain(|entry| entry.idempotency_key != idempotency_key);
            journal.save_atomic(journal_path)?;
        }
        return Err(KEEP_RESET_REASON.into());
    }
    let consume_val = client.call(
        "account/rateLimitResetCredit/consume",
        json!({
            "idempotencyKey": idempotency_key,
            "creditId": credit_id,
        }),
        consume_deadline,
    )?;

    let outcome_str = consume_val
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("");

    match outcome_str {
        "noCredit" => {
            journal.mark_outcome(
                account_id,
                &credit_id,
                &idempotency_key,
                "not_offered",
                Some(outcome_str),
                observed_at_secs,
            );
            journal.save_atomic(journal_path)?;
            Ok(CodexClaimOutcome {
                status: ClaimResetStatus::NotOffered,
                reason: Some("no reset credit available".to_string()),
                reason_code: None,
                updated_usage: Some(reading.usage),
                idempotency_key: Some(idempotency_key),
            })
        }
        "nothingToReset" => {
            if usage_is_open {
                // The next claim comes once a limit is full, and this one mustn't delay it.
                let ours = |entry: &ResetJournalEntry| entry.idempotency_key == idempotency_key;
                journal.entries.retain(|entry| !ours(entry));
            } else {
                journal.mark_outcome(
                    account_id,
                    &credit_id,
                    &idempotency_key,
                    "not_claimed",
                    Some(outcome_str),
                    observed_at_secs,
                );
            }
            journal.save_atomic(journal_path)?;
            Ok(CodexClaimOutcome {
                status: ClaimResetStatus::NotClaimed,
                reason: Some("nothing to reset".to_string()),
                reason_code: None,
                updated_usage: Some(reading.usage),
                idempotency_key: Some(idempotency_key),
            })
        }
        "reset" | "alreadyRedeemed" => {
            let mut verified = read_usage_on(&mut client, observed_at_secs, deadline, false)?;
            // After the lock wait and the consume. A session that was refused meanwhile goes on
            // only when this reading is newer than its refusal.
            let read_at = observed_at_secs + started.elapsed().as_secs();
            verified.usage.observed_at_secs = read_at;
            if !verified.verified_chatgpt
                || reading.account_id != verified.account_id
                || reading.email != verified.email
            {
                return Err("Codex redeemed a reset but the sign-in changed. Refresh usage before spending another.".into());
            }

            if verified.ordinary_usage_allowed && !verified.rate_limit_reached {
                journal.mark_outcome(
                    account_id,
                    &credit_id,
                    &idempotency_key,
                    "restored",
                    Some(outcome_str),
                    observed_at_secs,
                );
                journal.mark_restored_until(
                    &idempotency_key,
                    restored_until(&reading.usage, &verified.usage, read_at),
                );
                journal.save_atomic(journal_path)?;
                Ok(CodexClaimOutcome {
                    status: ClaimResetStatus::Restored,
                    reason: Some(format!("reset confirmed ({outcome_str})")),
                    reason_code: None,
                    updated_usage: Some(verified.usage),
                    idempotency_key: Some(idempotency_key),
                })
            } else {
                journal.mark_outcome(
                    account_id,
                    &credit_id,
                    &idempotency_key,
                    "not_claimed",
                    Some(outcome_str),
                    observed_at_secs,
                );
                journal.save_atomic(journal_path)?;
                Ok(CodexClaimOutcome {
                    status: ClaimResetStatus::NotClaimed,
                    reason: Some(format!(
                        "consume returned `{outcome_str}` but ordinary usage is still disallowed"
                    )),
                    reason_code: None,
                    updated_usage: Some(verified.usage),
                    idempotency_key: Some(idempotency_key),
                })
            }
        }
        other => {
            journal.mark_outcome(
                account_id,
                &credit_id,
                &idempotency_key,
                "not_claimed",
                if other.is_empty() { None } else { Some(other) },
                observed_at_secs,
            );
            journal.save_atomic(journal_path)?;
            Ok(CodexClaimOutcome {
                status: ClaimResetStatus::NotClaimed,
                reason: Some(format!("unexpected consume outcome `{other}`")),
                reason_code: None,
                updated_usage: Some(reading.usage),
                idempotency_key: Some(idempotency_key),
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountIdentity {
    account_type: Option<String>,
    account_id: Option<String>,
    email: Option<String>,
}

fn parse_account_identity(val: &Value) -> AccountIdentity {
    let target = val.get("account").filter(|v| v.is_object()).unwrap_or(val);

    let account_type = non_empty_str(target.get("type")).map(str::to_string);
    let account_id = non_empty_str(target.get("accountId"))
        .or_else(|| non_empty_str(target.get("account_id")))
        .or_else(|| non_empty_str(target.get("id")))
        .map(str::to_string);
    let email = non_empty_str(target.get("email")).map(str::to_string);

    AccountIdentity {
        account_type,
        account_id,
        email,
    }
}

fn verify_chatgpt_account(identity: &AccountIdentity) -> Result<(), String> {
    if let Some(ref account_type) = identity.account_type
        && account_type != "chatgpt"
    {
        return Err(format!(
            "unsupported Codex account type `{account_type}` (expected `chatgpt`)"
        ));
    }
    Ok(())
}

fn verify_account_stable(before: &AccountIdentity, after: &AccountIdentity) -> Result<(), String> {
    if before.account_id != after.account_id || before.email != after.email {
        return Err("Codex account identity changed mid-read".into());
    }
    Ok(())
}

struct AppServerClient {
    isolated: bool,
    auth_revision: u64,
    lines_rx: Receiver<io::Result<Option<String>>>,
    next_id: u64,
    stdin: Option<ChildStdin>,
    child: Child,
}

impl AppServerClient {
    fn spawn(
        codex_bin: &str,
        config_dir: Option<&Path>,
        deadline: Instant,
        child_cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(codex_bin);
        if let Some(cwd) = child_cwd {
            cmd.current_dir(cwd);
        }
        Self::launch(cmd, config_dir, deadline)
    }

    fn launch(
        mut cmd: Command,
        config_dir: Option<&Path>,
        deadline: Instant,
    ) -> Result<Self, String> {
        cmd.args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if let Some(dir) = config_dir {
            cmd.env("CODEX_HOME", dir);
        }

        Self::start(cmd, deadline, false)
    }

    fn start(mut cmd: Command, deadline: Instant, isolated: bool) -> Result<Self, String> {
        let codex_bin = cmd.get_program().to_string_lossy().into_owned();
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("failed to spawn `{codex_bin}` app-server: {err}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to open codex app-server stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to open codex app-server stdout".to_string())?;

        let (tx, rx) = mpsc::sync_channel(8);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                const MAX_FRAME_BYTES: u64 = 1024 * 1024;
                match std::io::Read::take(&mut reader, MAX_FRAME_BYTES + 1).read_line(&mut line) {
                    Ok(n) if n as u64 > MAX_FRAME_BYTES => {
                        let _ = tx.send(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Oversized Codex RPC frame",
                        )));
                        break;
                    }
                    Ok(0) => {
                        let _ = tx.send(Ok(None));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Ok(Some(line))).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        });

        let mut client = Self {
            isolated,
            child,
            stdin: Some(stdin),
            lines_rx: rx,
            next_id: 1,
            auth_revision: 0,
        };
        // App-server rejects account methods until each connection completes
        // the handshake. Share the caller's deadline with the usage/reset work.
        let mut params = json!({"clientInfo":{"name":"vapor","version":env!("CARGO_PKG_VERSION")}});
        if isolated {
            params["capabilities"] = json!({"experimentalApi":true});
        }
        client.call("initialize", params, deadline)?;
        client.send_message(
            "initialized",
            json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
            deadline,
        )?;
        Ok(client)
    }

    /// Returns the id that the reply will have.
    fn request(&mut self, method: &str, params: Value, deadline: Instant) -> Result<u64, String> {
        let req_id = self.next_id;
        self.next_id += 1;

        let request = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        self.send_message(method, request, deadline)?;
        Ok(req_id)
    }

    fn call(&mut self, method: &str, params: Value, deadline: Instant) -> Result<Value, String> {
        let req_id = self.request(method, params, deadline)?;
        if self.isolated {
            return self.isolated_reply(req_id, deadline);
        }

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "timed out waiting for JSON-RPC `{method}` response"
                ));
            }

            let line = match self.lines_rx.recv_timeout(remaining) {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "codex app-server closed stdout before answering `{method}`"
                    ));
                }
                Ok(Err(err)) => {
                    return Err(format!(
                        "failed reading codex app-server stdout for `{method}`: {err}"
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "timed out waiting for JSON-RPC `{method}` response"
                    ));
                }
            };

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };

            if msg.get("method").and_then(Value::as_str) == Some("account/updated") {
                self.auth_revision += 1;
            }
            let Some(msg_id) = msg.get("id") else {
                // JSON-RPC notification (no id): skip.
                continue;
            };
            if msg_id.is_null() {
                continue;
            }

            let matches_id = msg_id.as_u64() == Some(req_id)
                || msg_id.as_str().and_then(|s| s.parse::<u64>().ok()) == Some(req_id);
            if !matches_id {
                continue;
            }

            if let Some(err_val) = msg.get("error").filter(|v| !v.is_null()) {
                let code = err_val
                    .get("code")
                    .and_then(Value::as_i64)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                let message = err_val
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown JSON-RPC error");
                return Err(format!(
                    "{REFUSAL}{method}` failed (code {code}): {message}"
                ));
            }

            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn send_message(
        &mut self,
        method: &str,
        message: Value,
        deadline: Instant,
    ) -> Result<(), String> {
        let encoded = serde_json::to_string(&message)
            .map_err(|err| format!("failed to encode JSON-RPC message `{method}`: {err}"))?;
        if self.isolated {
            return self.isolated_write(encoded, deadline);
        }
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "codex app-server stdin closed".to_string())?;
        writeln!(stdin, "{encoded}")
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("failed to write JSON-RPC message `{method}`: {err}"))
    }
}

impl Drop for AppServerClient {
    fn drop(&mut self) {
        self.stdin.take();
        if self.isolated {
            let _ = vapor_os::process::kill_group(self.child.id());
        }
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct JournalLockGuard {
    lock_path: PathBuf,
}

impl JournalLockGuard {
    fn acquire(journal_path: &Path, deadline: Instant) -> Result<Self, String> {
        if let Some(parent) = journal_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create journal directory `{}`: {err}",
                    parent.display()
                )
            })?;
        }

        let lock_path = lock_path_for(journal_path);
        let wait_until = deadline.min(Instant::now() + MAX_LOCK_WAIT);

        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let _ = writeln!(file, "pid={} ts={}", std::process::id(), now_secs);
                    let _ = file.sync_all();
                    return Ok(Self { lock_path });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if is_stale_lock(&lock_path) {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    let remaining = wait_until.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(format!(
                            "timed out acquiring codex reset journal lock `{}`",
                            lock_path.display()
                        ));
                    }
                    thread::sleep(LOCK_RETRY_INTERVAL.min(remaining));
                }
                Err(err) => {
                    return Err(format!(
                        "failed to acquire codex reset journal lock `{}`: {err}",
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for JournalLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn lock_path_for(journal_path: &Path) -> PathBuf {
    let mut os = journal_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn is_stale_lock(lock_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(lock_path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age > STALE_LOCK_AGE,
        Err(_) => false,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ResetJournal {
    #[serde(default)]
    entries: Vec<ResetJournalEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResetJournalEntry {
    account_id: String,
    credit_id: String,
    idempotency_key: String,
    status: String,
    created_at_secs: u64,
    updated_at_secs: u64,
    #[serde(default)]
    outcome: Option<String>,
    /// When the window a confirmed reset opened resets, as the provider reported right
    /// after the reset. Absent in journals written before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_until_secs: Option<u64>,
}

impl ResetJournalEntry {
    fn unresolved_until(&self) -> Option<u64> {
        let settled = matches!(self.status.as_str(), "restored" | "not_offered")
            || self.outcome.as_deref() == Some("nothingToReset");
        (!settled).then(|| self.updated_at_secs.saturating_add(DEFAULT_WEEKLY_SECS))
    }

    /// Whether this claim may have spent a credit: the provider reported a reset, or the
    /// outcome of the consume is unknown.
    fn may_have_spent(&self) -> bool {
        self.status == "pending"
            || matches!(self.outcome.as_deref(), Some("reset" | "alreadyRedeemed"))
    }
}

impl ResetJournal {
    /// Whether an earlier claim for `account_id` spent a credit on a window that has not
    /// reset at `now_secs`. Without a known reset time, a claim counts for
    /// [`AUTO_CLAIM_COOLDOWN_SECS`] after it was recorded.
    fn spent_on_open_window(&self, account_id: &str, now_secs: u64) -> bool {
        now_secs < self.spent_until(account_id)
    }

    fn spent_until(&self, account_id: &str) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.account_id == account_id && entry.may_have_spent())
            .map(|entry| match entry.restored_until_secs {
                // The time was measured from the re-read, which comes after the recorded
                // time by the lock wait and the consume: an hour more covers them.
                Some(until)
                    if until > entry.updated_at_secs
                        && until - entry.updated_at_secs <= RESTORED_UNTIL_MAX_SECS + 3_600 =>
                {
                    until
                }
                _ => entry
                    .updated_at_secs
                    .saturating_add(AUTO_CLAIM_COOLDOWN_SECS),
            })
            .max()
            .unwrap_or(0)
    }

    fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    return Ok(Self::default());
                }
                serde_json::from_str(&raw).map_err(|err| {
                    format!(
                        "failed to parse codex reset journal `{}`: {err}",
                        path.display()
                    )
                })
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!(
                "failed to read codex reset journal `{}`: {err}",
                path.display()
            )),
        }
    }

    fn upsert_pending(
        &mut self,
        account_id: &str,
        credit_id: &str,
        observed_at_secs: u64,
    ) -> String {
        if let Some(existing) = self.entries.iter_mut().find(|e| {
            e.account_id == account_id && e.credit_id == credit_id && e.status == "pending"
        }) {
            existing.updated_at_secs = observed_at_secs;
            return existing.idempotency_key.clone();
        }

        let key = generate_idempotency_key(account_id, credit_id, observed_at_secs);
        self.entries.push(ResetJournalEntry {
            account_id: account_id.to_string(),
            credit_id: credit_id.to_string(),
            idempotency_key: key.clone(),
            status: "pending".to_string(),
            created_at_secs: observed_at_secs,
            updated_at_secs: observed_at_secs,
            outcome: None,
            restored_until_secs: None,
        });
        key
    }

    fn mark_outcome(
        &mut self,
        account_id: &str,
        credit_id: &str,
        idempotency_key: &str,
        status: &str,
        outcome: Option<&str>,
        observed_at_secs: u64,
    ) {
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| {
            e.account_id == account_id
                && e.credit_id == credit_id
                && e.idempotency_key == idempotency_key
        }) {
            entry.status = status.to_string();
            entry.outcome = outcome.map(str::to_string);
            entry.updated_at_secs = observed_at_secs;
        }
    }

    fn mark_restored_until(&mut self, idempotency_key: &str, until: Option<u64>) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.idempotency_key == idempotency_key)
        {
            entry.restored_until_secs = until;
        }
    }

    fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create journal directory `{}`: {err}",
                    parent.display()
                )
            })?;
        }

        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| format!("failed to serialize codex reset journal: {err}"))?;

        let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(format!(".tmp.{}.{seq}", std::process::id()));
        let tmp_path = PathBuf::from(tmp_os);

        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to write temporary codex reset journal `{}`: {err}",
                tmp_path.display()
            ));
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to rename codex reset journal into `{}`: {err}",
                path.display()
            ));
        }

        Ok(())
    }
}

fn generate_idempotency_key(account_id: &str, credit_id: &str, observed_at_secs: u64) -> String {
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);

    let mut hasher = Sha256::new();
    hasher.update(account_id.as_bytes());
    hasher.update(b":");
    hasher.update(credit_id.as_bytes());
    hasher.update(b":");
    hasher.update(observed_at_secs.to_le_bytes());
    hasher.update(now_nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(seq.to_le_bytes());
    let digest = hasher.finalize();

    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Set UUID v4 version and RFC 4122 variant bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
#[test]
fn onboarding_key_matches_qualified_seat_proof_and_separates_workspaces() {
    let one = onboarding_key("org-123", "Member@Example.Test", Some("Work"));
    assert_eq!(
        one,
        "c7bf32e4e02e1a26272a43acd60c0a5ab4695395fcff070d926cbc573683ceeb"
    );
    assert_ne!(
        one,
        onboarding_key("org-124", "Member@Example.Test", Some("Work"))
    );
    assert_ne!(one, onboarding_key("org-123", "Member@Example.Test", None));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_usage::test_dir;
    use proptest::prelude::*;

    #[test]
    fn codex_reports_a_limit_when_only_paid_usage_remains() {
        let mut reply = json!({
            "rateLimits": {
                "primary": {"usedPercent": 50, "windowDurationMins": 300},
                "credits": {"hasCredits": true, "balance": "20"}
            }
        });
        for allowed in [false, true] {
            reply["ordinaryUsageAllowed"] = json!(allowed);
            let reading = parse_rate_limits_response(&reply, 100).unwrap();
            assert_eq!(reading.rate_limit_reached, !allowed);
            assert_eq!(reading.ordinary_usage_allowed, allowed);
            assert!(!reading.usage.earned_reset_available);
            assert_eq!(reading.usage.five_hour.unwrap().used, BasisPoints(5_000));
        }
    }

    #[test]
    fn parse_rate_limits_windows_credits_filtering_and_sorting() {
        let observed = 1_764_870_000u64;
        let payload = json!({
            "accountId": "acct_123",
            "email": "user@example.com",
            "ordinaryUsageAllowed": false,
            "rateLimitReachedType": "rate_limit_reached",
            "rateLimitsByLimitId": {
                "codex": {
                    "primary": {
                        "usedPercent": 98.5,
                        "resetsAt": 1_764_880_000u64,
                        "windowDurationMins": 300
                    },
                    "secondary": {
                        "usedPercent": 42,
                        "resetsAt": 1_765_400_000u64,
                        "windowDurationMins": 10_080
                    }
                }
            },
            "rateLimitResetCredits": {
                "availableCount": 2,
                "credits": [
                    {
                        "creditId": "cred-later",
                        "status": "available",
                        "resetType": "codexRateLimits",
                        "expiresAt": observed + 7200
                    },
                    {
                        "creditId": "cred-expired",
                        "status": "available",
                        "resetType": "codexRateLimits",
                        "expiresAt": observed
                    },
                    {
                        "creditId": "cred-redeemed",
                        "status": "redeemed",
                        "resetType": "codexRateLimits",
                        "expiresAt": observed + 100
                    },
                    {
                        "creditId": "cred-other-type",
                        "status": "available",
                        "resetType": "otherLimits",
                        "expiresAt": observed + 50
                    },
                    {
                        "creditId": "cred-earliest",
                        "status": "available",
                        "resetType": "codexRateLimits",
                        "expiresAt": observed + 1800
                    },
                    {
                        "creditId": "cred-no-expiry",
                        "status": "available",
                        "resetType": "codexRateLimits"
                    }
                ]
            }
        });

        let reading = parse_rate_limits_response(&payload, observed).expect("parse response");
        assert_eq!(reading.account_id.as_deref(), Some("acct_123"));
        assert_eq!(reading.email.as_deref(), Some("user@example.com"));
        assert!(!reading.ordinary_usage_allowed);
        assert!(reading.rate_limit_reached);
        assert!(reading.usage.earned_reset_available);
        assert_eq!(reading.usage.observed_at_secs, observed);

        let five_hour = reading.usage.five_hour.expect("five_hour");
        assert_eq!(five_hour.used, BasisPoints(9_850));
        assert_eq!(five_hour.resets_at_secs, Some(1_764_880_000));
        assert_eq!(five_hour.window_secs, 18_000);

        let weekly = reading.usage.weekly.expect("weekly");
        assert_eq!(weekly.used, BasisPoints(4_200));
        assert_eq!(weekly.resets_at_secs, Some(1_765_400_000));
        assert_eq!(weekly.window_secs, 604_800);

        let ids: Vec<&str> = reading
            .available_credits
            .iter()
            .map(|c| c.credit_id.as_str())
            .collect();
        assert_eq!(ids, vec!["cred-earliest", "cred-later", "cred-no-expiry"]);
    }

    #[test]
    fn parse_rate_limits_fallback_and_no_credits() {
        let observed = 1_764_870_000u64;
        let payload = json!({
            "ordinaryUsageAllowed": true,
            "rateLimits": {
                "primary": {
                    "usedPercent": 150.0,
                    "resetsAt": 1_764_880_000u64
                },
                "secondary": {
                    "usedPercent": -10.0
                }
            },
            "rateLimitResetCredits": {
                "availableCount": 0,
                "credits": []
            }
        });

        let reading = parse_rate_limits_response(&payload, observed).expect("parse fallback");
        assert!(reading.ordinary_usage_allowed);
        assert!(!reading.rate_limit_reached);
        assert!(!reading.usage.earned_reset_available);
        assert!(reading.available_credits.is_empty());
        assert_eq!(
            reading.usage.five_hour.as_ref().map(|w| w.used),
            Some(BasisPoints::FULL)
        );
        assert_eq!(
            reading.usage.five_hour.as_ref().map(|w| w.window_secs),
            Some(DEFAULT_FIVE_HOUR_SECS)
        );
        assert_eq!(
            reading.usage.weekly.as_ref().map(|w| w.used),
            Some(BasisPoints::ZERO)
        );
        assert_eq!(
            reading.usage.weekly.as_ref().map(|w| w.window_secs),
            Some(DEFAULT_WEEKLY_SECS)
        );
    }

    #[test]
    fn parse_rate_limits_single_weekly_primary_and_gated_earned_reset() {
        let observed = 1_796_538_905u64;
        // Real prolite payload shape: primary is a 7-day window (10080 mins), secondary is null,
        // rateLimitReachedType is nested inside rateLimits.
        let exhausted_payload = json!({
            "ordinaryUsageAllowed": false,
            "rateLimits": {
                "primary": {
                    "usedPercent": 100,
                    "windowDurationMins": 10080,
                    "resetsAt": 1_797_131_621u64
                },
                "secondary": null,
                "rateLimitReachedType": "rate_limit_reached"
            },
            "rateLimitResetCredits": {
                "availableCount": 1,
                "credits": [
                    {
                        "id": "RateLimitResetCredit_abc",
                        "resetType": "codexRateLimits",
                        "status": "available",
                        "expiresAt": observed + 3600
                    }
                ]
            }
        });

        let reading = parse_rate_limits_response(&exhausted_payload, observed).unwrap();
        assert!(reading.rate_limit_reached);
        assert!(!reading.ordinary_usage_allowed);
        assert!(reading.usage.earned_reset_available);
        assert!(reading.usage.five_hour.is_none());
        let weekly = reading.usage.weekly.expect("7d primary mapped to weekly");
        assert_eq!(weekly.used, BasisPoints::FULL);
        assert_eq!(weekly.window_secs, 604_800);

        // When ordinary usage is still allowed, available credits must NOT advertise Claim Reset.
        let open_payload = json!({
            "ordinaryUsageAllowed": true,
            "rateLimits": {
                "primary": {
                    "usedPercent": 20,
                    "windowDurationMins": 10080,
                    "resetsAt": 1_797_131_621u64
                },
                "secondary": null
            },
            "rateLimitResetCredits": {
                "availableCount": 1,
                "credits": [
                    {
                        "id": "RateLimitResetCredit_abc",
                        "resetType": "codexRateLimits",
                        "status": "available",
                        "expiresAt": observed + 3600
                    }
                ]
            }
        });
        let open_reading = parse_rate_limits_response(&open_payload, observed).unwrap();
        assert!(open_reading.ordinary_usage_allowed);
        assert!(!open_reading.rate_limit_reached);
        assert_eq!(open_reading.available_credits.len(), 1);
        assert!(!open_reading.usage.earned_reset_available);
    }

    #[test]
    fn a_reset_that_codex_only_counts_is_still_there() {
        // Codex looks the details up on its own. When that fails, it answers with the count.
        let payload = json!({
            "ordinaryUsageAllowed": false,
            "rateLimits": {
                "primary": {
                    "usedPercent": 100,
                    "windowDurationMins": 10080,
                    "resetsAt": 1_797_131_621u64
                },
                "secondary": null,
                "rateLimitReachedType": "rate_limit_reached"
            },
            "rateLimitResetCredits": {"availableCount": 2, "credits": null}
        });
        let reading = parse_rate_limits_response(&payload, 1_796_538_905).unwrap();
        assert!(reading.usage.earned_reset_available);
    }

    #[cfg(unix)]
    fn write_mock_codex(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        vapor_test_support::write_ready_script(&path, body, 0o755);
        path
    }

    #[test]
    fn only_a_positive_reset_count_can_stand_in_for_missing_details_at_a_limit() {
        for (credits, available) in [
            (json!({"availableCount": 1}), true),
            (json!({"availableCount": 0}), false),
            (json!({"availableCount": -1}), false),
            (json!({"availableCount": 1.5}), false),
            (json!({"availableCount": "1"}), false),
            (json!({"availableCount": 1, "credits": []}), false),
            (
                json!({"availableCount": 1, "credits": [{"status": "redeemed"}]}),
                false,
            ),
        ] {
            for allowed in [true, false] {
                let reply = json!({
                    "ordinaryUsageAllowed": allowed,
                    "rateLimitResetCredits": credits,
                });
                let reading = parse_rate_limits_response(&reply, 100).unwrap();
                assert_eq!(reading.usage.earned_reset_available, available && !allowed);
                assert!(reading.available_credits.is_empty());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_reset_count_without_an_id_never_starts_a_claim() {
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let bin = write_mock_codex(
            &dir,
            "count-only",
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read"'*) out='{"account":{"type":"chatgpt","accountId":"test"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        out='{"ordinaryUsageAllowed":false,"rateLimits":{"primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":500000}},"rateLimitResetCredits":{"availableCount":2,"credits":null}}' ;;
    *) exit 1 ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
        );
        let outcome = claim_codex_reset_sync(
            bin.to_str().unwrap(),
            None,
            "codex:test",
            &journal,
            100,
            Duration::from_secs(5),
            ClaimRequester::Unattended,
        )
        .unwrap();
        assert_eq!(outcome.status, ClaimResetStatus::NotClaimed);
        assert!(outcome.updated_usage.unwrap().earned_reset_available);
        assert!(outcome.idempotency_key.is_none());
        assert!(!journal.exists());
    }

    #[cfg(unix)]
    #[test]
    fn onboarding_missing_limits_id_retains_subject_but_conflicting_id_declines() {
        let dir = test_dir();
        // A shell script, not Python: the test starts it three times, and on a loaded
        // runner a Python start alone outlasted the deadline. Requests arrive as compact
        // JSON with sorted keys, so `id` comes first and `params` last. An `account/read`
        // that asks for a token refresh ends the mock, which fails the lookup.
        let bin = write_mock_codex(
            &dir,
            "fake-codex",
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read","params":{"refreshToken":false}}') out='{"account":{"type":"chatgpt","email":"test@example.test","accountId":"expected"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        out='{"rateLimits":{}}'
        if [ -f notify ]; then
            echo '{"method":"account/updated","params":{}}'
            out='{"accountId":"expected"}'
        fi
        [ -f conflict ] && out='{"accountId":"conflict"}' ;;
    *) exit 1 ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
        );
        // Each lookup ends as soon as the mock answers, so the deadline only bounds a
        // broken mock; it is long enough that a slow process start cannot reach it.
        let lookup =
            || onboarding_login(bin.to_str().unwrap(), &dir, true, Duration::from_secs(20));
        let observed = lookup().unwrap().unwrap();
        assert_eq!(observed.email, "test@example.test");
        assert!(observed.identity.is_none());
        fs::write(dir.join("notify"), "").unwrap();
        let confirmed = lookup().unwrap().unwrap();
        assert_eq!(confirmed.email, "test@example.test");
        assert!(confirmed.identity.is_none());
        fs::write(dir.join("conflict"), "").unwrap();
        assert!(lookup().unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn usage_keeps_the_keychain_login_and_confirms_a_missing_account() {
        let dir = test_dir();
        let config = "cli_auth_credentials_store = \"keyring\"\n";
        fs::write(dir.join("config.toml"), config).unwrap();
        let bin = write_mock_codex(
            &dir,
            "codex",
            r#"#!/bin/sh
[ . -ef "$CODEX_HOME" ] || exit 1
echo "$*" >> calls
case "$*" in *cli_auth_credentials_store*) exit 1 ;; esac
account='{"account":{"type":"chatgpt","email":"active@example.test"}}'
if [ -f missing ]; then
    rm missing
    account='{"account":null,"requiresOpenaiAuth":true}'
elif [ -f interrupted ]; then
    exit 1
fi
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read"'*) out=$account ;;
    *'"method":"account/rateLimits/read"'*) out='{"rateLimits":{"primary":{"usedPercent":12}}}' ;;
    *) exit 1 ;;
    esac
    printf '{"id":%s,"result":%s}\n' "${id%%,*}" "$out"
done
"#,
        );
        let bin = bin.to_str().unwrap();
        let timeout = Duration::from_secs(20);
        let login = onboarding_login(bin, &dir, false, timeout)
            .unwrap()
            .unwrap();
        let probe = || probe_codex_usage_sync(bin, Some(&dir), 1, timeout);
        assert_eq!(probe().unwrap().email.as_ref(), Some(&login.email));
        fs::write(dir.join("missing"), "").unwrap();
        let reading = probe().unwrap();
        assert_eq!(reading.email, Some(login.email));
        assert_eq!(reading.usage.five_hour.unwrap().used, BasisPoints(1200));
        fs::write(dir.join("missing"), "").unwrap();
        fs::write(dir.join("interrupted"), "").unwrap();
        assert_ne!(no_reading(&probe().unwrap_err()), SIGNED_OUT);
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(!calls.contains("cli_auth_credentials_store"));
        // Discovery and both sign-out confirmations use the login's own settings.
        let native = "app-server --listen stdio://";
        let usage = format!("{} {native}", CODEX_PROFILE_PINS.join(" "));
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [native, &usage, &usage, native, &usage, native]
        );
        assert_eq!(fs::read_to_string(dir.join("config.toml")).unwrap(), config);
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_stays_silent_is_no_answer_about_the_login() {
        let dir = test_dir();
        let silent = write_mock_codex(
            &dir,
            "silent-codex",
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        );
        let Err(error) = onboarding_login(
            silent.to_str().unwrap(),
            &dir,
            false,
            Duration::from_millis(50),
        ) else {
            panic!("a silent helper cannot report a login or its absence");
        };
        assert!(error.contains("timed out waiting for JSON-RPC `initialize`"));
        assert!(
            onboarding_login("/nonexistent/codex", &dir, false, Duration::from_secs(20)).is_err()
        );

        let signed_out = write_mock_codex(
            &dir,
            "signed-out-codex",
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *) out='{"account":null,"requiresOpenaiAuth":true}' ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
        );
        // The deadline only bounds a broken mock: the answer arrives at once.
        let answer = onboarding_login(
            signed_out.to_str().unwrap(),
            &dir,
            false,
            Duration::from_secs(20),
        );
        assert!(matches!(answer, Ok(None)));
        let mock = signed_out.to_str().unwrap();
        let read = probe_codex_usage_sync(mock, Some(&dir), 1, Duration::from_secs(20));
        assert_eq!(no_reading(&read.unwrap_err()), SIGNED_OUT);

        // An error reply is an answer too, whichever request the helper refuses.
        for refused in ["initialize", "account/read"] {
            let refusing = write_mock_codex(
                &dir,
                &format!("refusing-{}", refused.replace('/', "-")),
                &r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"REFUSED"'*) echo "{\"id\":$id,\"error\":{\"code\":-32600,\"message\":\"no\"}}" ;;
    *) echo "{\"id\":$id,\"result\":{}}" ;;
    esac
done
"#
                .replace("REFUSED", refused),
            );
            let answer = onboarding_login(
                refusing.to_str().unwrap(),
                &dir,
                false,
                Duration::from_secs(20),
            );
            assert!(matches!(answer, Ok(None)), "{refused}");
        }
    }

    #[test]
    fn weekly_only_primary_is_a_weekly_meter() {
        let raw = json!({"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":5,"windowDurationMins":10080}},"spark":{"primary":{"usedPercent":9,"windowDurationMins":10080}}}});
        let usage = parse_rate_limits_response(&raw, 1).unwrap().usage;
        assert!(usage.five_hour.is_none());
        assert_eq!(usage.weekly.unwrap().used, BasisPoints(500));
        assert!(usage.groups[0].five_hour.is_none());
        assert_eq!(
            usage.groups[0].weekly.as_ref().unwrap().used,
            BasisPoints(900)
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejected_initialization_prevents_usage_and_reset_mutation() {
        let dir = test_dir();
        let journal_path = dir.join("resets.json");
        let bin = write_mock_codex(
            &dir,
            "mock-codex",
            r#"#!/bin/sh
IFS= read -r line
case "$line" in '{"id":'[0-9]*',"jsonrpc":"2.0","method":"initialize",'*) ;; *) exit 1 ;; esac
id=${line#'{"id":'}
id=${id%%,*}
echo "{\"id\":$id,\"error\":{\"code\":-32600,\"message\":\"you@example.com rejected\"}}"
# Any account request after a rejected handshake is a protocol violation.
IFS= read -r line && exit 1
exit 0
"#,
        );
        // The deadline only bounds a broken mock: the rejection arrives at once.
        let probe_error = probe_codex_usage_sync(
            bin.to_str().unwrap(),
            None,
            1_764_870_000,
            Duration::from_secs(20),
        )
        .expect_err("rejected initialization must stop probing");
        assert!(probe_error.contains("`initialize` failed"));
        assert_eq!(no_reading(&probe_error), "Codex refused to show its limits");

        let claim_error = claim_codex_reset_sync(
            bin.to_str().unwrap(),
            None,
            "codex:test",
            &journal_path,
            1_764_870_000,
            Duration::from_secs(20),
            ClaimRequester::Person,
        )
        .expect_err("rejected initialization must stop reset claiming");
        assert!(claim_error.contains("`initialize` failed"));
        assert!(!journal_path.exists());
        assert!(!lock_path_for(&journal_path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn initialization_uses_the_probe_deadline() {
        let dir = test_dir();
        let bin = write_mock_codex(
            &dir,
            "mock-codex",
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        );
        let error = probe_codex_usage_sync(
            bin.to_str().unwrap(),
            None,
            1_764_870_000,
            Duration::from_millis(50),
        )
        .expect_err("a silent initialization must time out");
        assert!(error.contains("timed out waiting for JSON-RPC `initialize`"));
        assert_eq!(no_reading(&error), "Codex took too long to answer");
        let missing = dir.join("missing");
        let missing = missing.to_str().unwrap();
        let error = probe_codex_usage_sync(missing, None, 0, Duration::ZERO).unwrap_err();
        assert_eq!(no_reading(&error), "Codex didn't start");
        assert_eq!(
            no_reading("unsupported Codex account type `you@example.com`"),
            "Codex showed no limits"
        );
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_probe_reads_chatgpt_usage_even_with_a_local_model_provider() {
        let dir = test_dir();
        let codex_home = dir.join("codex-home");
        fs::create_dir_all(&codex_home).unwrap();
        fs::write(
            codex_home.join("config.toml"),
            "model_provider = \"local\"\n",
        )
        .unwrap();
        let observed = 1_764_870_000u64;

        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys

assert "app-server" in sys.argv and "--listen" in sys.argv and "stdio://" in sys.argv
assert os.environ.get("CODEX_HOME") == {codex_home:?}
assert 'forced_login_method="chatgpt"' in sys.argv
assert 'chatgpt_base_url="https://chatgpt.com/backend-api/"' in sys.argv

# Emit a notification before responding to verify notifications are skipped.
print(json.dumps({{"jsonrpc": "2.0", "method": "codex/ready", "params": {{}}}}), flush=True)

initialized = False
acknowledged = False
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        assert not initialized
        assert req["params"]["clientInfo"]["name"] == "vapor"
        initialized = True
        print(json.dumps({{"id": rid, "result": {{"userAgent": "mock-codex"}}}}), flush=True)
        continue
    if method == "initialized":
        assert initialized and not acknowledged and "id" not in req
        acknowledged = True
        continue
    if not acknowledged:
        print(json.dumps({{"id": rid, "error": {{"code": -32600, "message": "Not initialized"}}}}), flush=True)
        continue
    if method == "account/read" and 'model_provider="openai"' not in sys.argv:
        resp = {{"id": rid, "result": {{"account": None, "requiresOpenaiAuth": False}}}}
    elif method == "account/read":
        resp = {{
            "jsonrpc": "2.0",
            "id": rid,
            "result": {{
                "account": {{
                    "type": "chatgpt",
                    "accountId": "acct_probe_1",
                    "email": "probe@example.com"
                }}
            }}
        }}
    elif method == "account/rateLimits/read":
        # Interleave a notification right before the response.
        print(json.dumps({{"jsonrpc": "2.0", "method": "heartbeat", "params": {{}}}}), flush=True)
        resp = {{
            "jsonrpc": "2.0",
            "id": rid,
            "result": {{
                "accountId": "acct_probe_1",
                "ordinaryUsageAllowed": True,
                "rateLimitReachedType": None,
                "rateLimitsByLimitId": {{
                    "codex": {{
                        "primary": {{
                            "usedPercent": 35,
                            "resetsAt": {resets_5h},
                            "windowDurationMins": 300
                        }},
                        "secondary": {{
                            "usedPercent": 60,
                            "resetsAt": {resets_7d},
                            "windowDurationMins": 10080
                        }}
                    }}
                }},
                "rateLimitResetCredits": {{
                    "availableCount": 1,
                    "credits": [
                        {{
                            "creditId": "cred-abc",
                            "status": "available",
                            "resetType": "codexRateLimits",
                            "expiresAt": {credit_exp}
                        }}
                    ]
                }}
            }}
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": rid, "error": {{"code": -32601, "message": "unknown"}}}}
    print(json.dumps(resp), flush=True)
"#,
            codex_home = codex_home.to_string_lossy(),
            resets_5h = observed + 3600,
            resets_7d = observed + 86400,
            credit_exp = observed + 7200,
        );

        let bin = write_mock_codex(&dir, "mock-codex", &script);
        let reading = probe_codex_usage_sync(
            bin.to_str().unwrap(),
            Some(&codex_home),
            observed,
            Duration::from_secs(5),
        )
        .expect("probe should succeed");

        assert!(reading.verified_chatgpt);
        assert_eq!(reading.account_id.as_deref(), Some("acct_probe_1"));
        assert_eq!(reading.email.as_deref(), Some("probe@example.com"));
        assert!(reading.ordinary_usage_allowed);
        assert!(!reading.rate_limit_reached);
        // Ordinary usage is allowed (35%/60%), so earned_reset_available stays false even though a credit exists.
        assert!(!reading.usage.earned_reset_available);
        assert_eq!(reading.usage.five_hour.unwrap().used, BasisPoints(3_500));
        assert_eq!(reading.usage.weekly.unwrap().used, BasisPoints(6_000));
        assert_eq!(reading.available_credits.len(), 1);
        assert_eq!(reading.available_credits[0].credit_id, "cred-abc");
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_claim_codex_reset_happy_path_persists_journal_before_consume() {
        let dir = test_dir();
        let journal_path = dir.join("codex-resets.json");
        fs::write(
            dir.join("config.toml"),
            "cli_auth_credentials_store = \"keyring\"\n",
        )
        .unwrap();
        let observed = 1_764_870_000u64;

        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys

journal_path = {journal_path:?}
assert os.environ["CODEX_HOME"] == os.path.dirname(journal_path)
assert not any("cli_auth_credentials_store" in arg for arg in sys.argv)
assert 'model_provider="openai"' in sys.argv
assert 'forced_login_method="chatgpt"' in sys.argv
assert 'chatgpt_base_url="https://chatgpt.com/backend-api/"' in sys.argv
consumed = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params", {{}})
    if method == "initialize":
        resp = {{"id": rid, "result": {{"userAgent": "mock-codex"}}}}
    elif method == "initialized":
        continue
    elif method == "account/read":
        resp = {{
            "jsonrpc": "2.0",
            "id": rid,
            "result": {{"account": {{"type": "chatgpt", "accountId": "acct_claim_1"}}}}
        }}
    elif method == "account/rateLimits/read":
        if not consumed:
            resp = {{
                "jsonrpc": "2.0",
                "id": rid,
                "result": {{
                    "accountId": "acct_claim_1",
                    "ordinaryUsageAllowed": False,
                    "rateLimitReachedType": "rate_limit_reached",
                    "rateLimitsByLimitId": {{
                        "codex": {{
                            "primary": {{"usedPercent": 100, "resetsAt": {resets_5h}, "windowDurationMins": 300}}
                        }}
                    }},
                    "rateLimitResetCredits": {{
                        "availableCount": 2,
                        "credits": [
                            {{"creditId": "cred-late", "status": "available", "resetType": "codexRateLimits", "expiresAt": {late_exp}}},
                            {{"creditId": "cred-early", "status": "available", "resetType": "codexRateLimits", "expiresAt": {early_exp}}}
                        ]
                    }}
                }}
            }}
        else:
            resp = {{
                "jsonrpc": "2.0",
                "id": rid,
                "result": {{
                    "accountId": "acct_claim_1",
                    "ordinaryUsageAllowed": True,
                    "rateLimitReachedType": None,
                    "rateLimitsByLimitId": {{
                        "codex": {{
                            "primary": {{"usedPercent": 0, "resetsAt": {resets_5h}, "windowDurationMins": 300}}
                        }}
                    }},
                    "rateLimitResetCredits": {{"availableCount": 1, "credits": []}}
                }}
            }}
    elif method == "account/rateLimitResetCredit/consume":
        key = params.get("idempotencyKey")
        cid = params.get("creditId")
        # Verify the journal was atomically persisted with this pending key BEFORE consume!
        with open(journal_path, "r") as f:
            j = json.load(f)
        assert any(
            e["credit_id"] == cid and e["idempotency_key"] == key and e["status"] == "pending"
            for e in j.get("entries", [])
        ), f"journal missing pending entry before consume: {{j}}"
        assert cid == "cred-early", f"expected earliest credit, got {{cid}}"
        consumed = True
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{"outcome": "reset"}}}}
    else:
        resp = {{"jsonrpc": "2.0", "id": rid, "error": {{"code": -32601, "message": "unknown"}}}}
    print(json.dumps(resp), flush=True)
"#,
            journal_path = journal_path.to_string_lossy(),
            resets_5h = observed + 3600,
            early_exp = observed + 1800,
            late_exp = observed + 7200,
        );

        let bin = write_mock_codex(&dir, "mock-codex", &script);
        let outcome = claim_codex_reset_sync(
            bin.to_str().unwrap(),
            Some(&dir),
            "codex:acct_claim_1",
            &journal_path,
            observed,
            Duration::from_secs(5),
            ClaimRequester::Person,
        )
        .expect("claim should succeed");

        assert_eq!(outcome.status, ClaimResetStatus::Restored);
        assert!(outcome.idempotency_key.is_some());
        let updated = outcome.updated_usage.expect("updated usage");
        assert_eq!(updated.five_hour.unwrap().used, BasisPoints::ZERO);

        // Verify journal was updated to restored and lock file was cleaned up.
        assert!(!lock_path_for(&journal_path).exists());
        let journal = ResetJournal::load(&journal_path).expect("load journal");
        assert_eq!(journal.entries.len(), 1);
        assert_eq!(journal.entries[0].status, "restored");
        assert_eq!(journal.entries[0].credit_id, "cred-early");
        assert_eq!(
            Some(journal.entries[0].idempotency_key.clone()),
            outcome.idempotency_key
        );
    }

    fn flapping_codex(dir: &Path, count: &Path, before: u64, resets: u64, dies: bool) -> PathBuf {
        write_mock_codex(
            dir,
            "mock-codex",
            &flapping_script(count, before, resets, dies),
        )
    }

    /// A Codex app server at its limit with credits to spare, which reports the limit
    /// again in each new process. Its window resets at `before` until a credit is consumed,
    /// then at `resets`. With `dies`, it ends after a consume without answering.
    fn flapping_script(count: &Path, before: u64, resets: u64, dies: bool) -> String {
        flapping_window(count, before, resets, dies, 10_080)
    }

    fn flapping_window(count: &Path, before: u64, resets: u64, dies: bool, minutes: u32) -> String {
        format!(
            r#"#!/usr/bin/env python3
import json, sys
consumed = False
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {{"id": rid, "result": {{"userAgent": "mock-codex"}}}}
    elif method == "initialized":
        continue
    elif method == "account/read":
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{"account": {{"type": "chatgpt", "email": "seat@example.org"}}}}}}
    elif method == "account/rateLimits/read":
        used = 0 if consumed else 100
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{
            "ordinaryUsageAllowed": consumed,
            "rateLimitReachedType": None if consumed else "rate_limit_reached",
            "rateLimitsByLimitId": {{"codex": {{"primary": {{"usedPercent": used, "resetsAt": {resets} if consumed else {before}, "windowDurationMins": {minutes}}}}}}},
            "rateLimitResetCredits": {{"availableCount": 2, "credits": [
                {{"creditId": "cred-a", "status": "available", "resetType": "codexRateLimits", "expiresAt": {expires}}}
            ]}}
        }}}}
    elif method == "account/rateLimitResetCredit/consume":
        with open({count:?}, "a") as f:
            f.write("x")
        consumed = True
        if {dies}:
            sys.exit(0)
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{"outcome": "reset"}}}}
    else:
        resp = {{"jsonrpc": "2.0", "id": rid, "error": {{"code": -32601, "message": "unknown"}}}}
    print(json.dumps(resp), flush=True)
"#,
            expires = resets + 86_400,
            count = count.to_string_lossy(),
            dies = if dies { "True" } else { "False" },
        )
    }

    fn consumes(count: &Path) -> usize {
        fs::read_to_string(count).map_or(0, |s| s.len())
    }

    #[cfg(unix)]
    #[test]
    fn an_unattended_claim_redeems_one_credit_per_window_however_often_it_is_asked() {
        fn a_person_keeps_a_banked_reset_while_usage_is_open() {
            let dir = test_dir();
            let count = dir.join("count");
            let journal = dir.join("journal.json");
            let now = 1_764_870_000;
            let script = flapping_script(&count, now + 3600, now + 3600, false)
                .replace("0 if consumed else 100", "0 if consumed else 45")
                .replace(
                    "\"ordinaryUsageAllowed\": consumed",
                    "\"ordinaryUsageAllowed\": True",
                )
                .replace("None if consumed else \"rate_limit_reached\"", "None");
            let bin = write_mock_codex(&dir, "mock-codex", &script);
            let claim = |requester| {
                claim_codex_reset_sync(
                    bin.to_str().unwrap(),
                    None,
                    "codex:fixture",
                    &journal,
                    now,
                    Duration::from_secs(5),
                    requester,
                )
                .unwrap()
            };
            assert_eq!(
                claim(ClaimRequester::Unattended).status,
                ClaimResetStatus::NotClaimed
            );
            assert_eq!(consumes(&count), 0);
            assert_eq!(
                claim(ClaimRequester::Person).status,
                ClaimResetStatus::NotClaimed
            );
            assert_eq!(consumes(&count), 0);
        }

        a_person_keeps_a_banked_reset_while_usage_is_open();
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let observed = 1_764_870_000u64;
        let resets = observed + 7 * DAY_SECS;
        // The provider reports another reset time before the consume than after it: the
        // guard keeps the one read after.
        let bin = flapping_codex(&dir, &count, observed + 3 * DAY_SECS, resets, false);
        let claim = |at: u64, by: ClaimRequester| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &journal,
                at,
                Duration::from_secs(5),
                by,
            )
            .expect("claim runs")
        };

        assert_eq!(
            claim(observed, ClaimRequester::Unattended).status,
            ClaimResetStatus::Restored
        );
        // The provider reports the limit again at once and holds another credit.
        let again = claim(observed + 5, ClaimRequester::Unattended);
        assert_eq!(again.status, ClaimResetStatus::NotClaimed);
        assert_eq!(again.reason_code, Some(ClaimResetReason::SpentOnThisWindow));
        // A caller that shows only the daemon's reason still learns how to claim by hand.
        assert!(
            again
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("`vapor harness claim-reset codex:a`")),
            "{again:?}"
        );
        assert_eq!(consumes(&count), 1);
        let entries = ResetJournal::load(&journal).unwrap().entries;
        assert_eq!(entries[0].restored_until_secs, Some(resets));

        // A person who asks redeems one.
        assert_eq!(
            claim(observed + 10, ClaimRequester::Person).status,
            ClaimResetStatus::Restored
        );
        assert_eq!(consumes(&count), 2);
        // The stale meter cannot spend a credit after its window refreshes.
        assert_eq!(
            claim(resets, ClaimRequester::Unattended).status,
            ClaimResetStatus::NotClaimed
        );
        assert_eq!(consumes(&count), 2);

        // A new exhausted window can spend a credit.
        let (before, after) = (resets + 3 * DAY_SECS, resets + 7 * DAY_SECS);
        flapping_codex(&dir, &count, before, after, false);
        assert_eq!(
            claim(resets, ClaimRequester::Unattended).status,
            ClaimResetStatus::Restored
        );
        assert_eq!(consumes(&count), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_claim_whose_answer_was_lost_after_the_consume_blocks_the_next_unattended_one() {
        // The caller sees the claim fail, while the provider may have spent the credit.
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let observed = 1_764_870_000u64;
        let week = |at: u64| (at + 3 * DAY_SECS, at + 7 * DAY_SECS);
        let (before, after) = week(observed);
        let dying = flapping_codex(&dir, &count, before, after, true);
        let claim = |bin: &Path, at: u64| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &journal,
                at,
                Duration::from_secs(5),
                ClaimRequester::Unattended,
            )
        };
        assert!(claim(&dying, observed).is_err());
        assert_eq!(consumes(&count), 1);
        let later = observed + AUTO_CLAIM_COOLDOWN_SECS + 1;
        let (before, after) = week(later);
        let answering = flapping_codex(&dir, &count, before, after, false);
        for at in [observed + 5, later] {
            let again = claim(&answering, at).expect("claim runs");
            assert_eq!(again.status, ClaimResetStatus::NotClaimed);
            // SpentOnThisWindow would tell the person a credit was definitely used.
            assert_eq!(again.reason_code, None);
            assert!(again.idempotency_key.is_none());
        }
        assert_eq!(consumes(&count), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_codex_reply_cannot_trigger_a_second_consume_from_a_session() {
        let dir = test_dir();
        let path = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let now = 1_764_870_000;
        let week = |at: u64| (at + 3 * DAY_SECS, at + 7 * DAY_SECS);
        let (before, after) = week(now);
        let script = flapping_script(&count, before, after, false)
            .replace(r#""outcome": "reset""#, r#""outcome": "unknown""#);
        let bin = write_mock_codex(&dir, "mock-codex", &script);
        let claim = |at| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &path,
                at,
                Duration::from_secs(5),
                ClaimRequester::Unattended,
            )
            .unwrap()
        };
        assert_eq!(claim(now).status, ClaimResetStatus::NotClaimed);
        assert_eq!(consumes(&count), 1);
        let until = now + DEFAULT_WEEKLY_SECS;
        assert_eq!(automatic_claim_after(&path, "codex:a").unwrap(), until);
        assert_eq!(automatic_claim_after(&path, "codex:b").unwrap(), 0);
        assert!(claim(now + 1).idempotency_key.is_none());
        // A new reading names another credit, but the old reply is still uncertain.
        let (before, after) = week(until);
        let next = flapping_script(&count, before, after, false).replace("cred-a", "cred-b");
        write_mock_codex(&dir, "mock-codex", &next);
        let again = claim(until - 1);
        assert_eq!(again.status, ClaimResetStatus::NotClaimed);
        assert!(again.idempotency_key.is_none());
        assert_eq!(consumes(&count), 1);
        assert_eq!(automatic_claim_after(&path, "codex:a").unwrap(), until);
        assert_eq!(claim(until).status, ClaimResetStatus::Restored);
        assert_eq!(consumes(&count), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_restarted_weekly_window_keeps_its_time_and_blocks_a_claim_after_six_hours() {
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let observed = 1_764_870_000u64;
        // The reset restarts a weekly window: it ends a week after the re-read.
        let resets = observed + 7 * 86_400 + 30;
        let bin = flapping_codex(&dir, &count, observed + 3 * DAY_SECS, resets, false);
        let claim = |at: u64| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &journal,
                at,
                Duration::from_secs(5),
                ClaimRequester::Unattended,
            )
            .expect("claim runs")
        };
        assert_eq!(claim(observed).status, ClaimResetStatus::Restored);
        let entries = ResetJournal::load(&journal).unwrap().entries;
        assert_eq!(entries[0].restored_until_secs, Some(resets));
        let later = claim(observed + AUTO_CLAIM_COOLDOWN_SECS + 1);
        assert_eq!(later.reason_code, Some(ClaimResetReason::SpentOnThisWindow));
        assert_eq!(consumes(&count), 1);
    }

    #[cfg(unix)]
    #[test]
    fn two_sessions_claiming_for_one_account_at_once_redeem_one_credit() {
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let observed = 1_764_870_000u64;
        let (before, after) = (observed + 3 * DAY_SECS, observed + 7 * DAY_SECS);
        let bin = flapping_codex(&dir, &count, before, after, false);
        // Both wait on the journal's lock, held here until both have started.
        let held = JournalLockGuard::acquire(&journal, Instant::now() + Duration::from_secs(5))
            .expect("lock");
        let (started, ready) = std::sync::mpsc::channel();
        let claims: Vec<_> = (0..2)
            .map(|_| {
                let (bin, journal, started) = (bin.clone(), journal.clone(), started.clone());
                std::thread::spawn(move || {
                    started.send(()).unwrap();
                    claim_codex_reset_sync(
                        bin.to_str().unwrap(),
                        None,
                        "codex:a",
                        &journal,
                        observed,
                        Duration::from_secs(10),
                        ClaimRequester::Unattended,
                    )
                    .expect("claim runs")
                    .status
                })
            })
            .collect();
        ready.recv().unwrap();
        ready.recv().unwrap();
        drop(held);
        let mut statuses: Vec<_> = claims.into_iter().map(|c| c.join().unwrap()).collect();
        statuses.sort_by_key(|s| format!("{s:?}"));
        assert_eq!(
            statuses,
            [ClaimResetStatus::NotClaimed, ClaimResetStatus::Restored]
        );
        assert_eq!(consumes(&count), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_unattended_claim_keeps_the_credit_when_the_limit_ends_within_the_hour() {
        let dir = test_dir();
        let journal = dir.join("codex-resets.json");
        let count = dir.join("consumed");
        let observed = 1_764_870_000u64;
        let bin = flapping_codex(&dir, &count, observed + 600, observed + 18_000, false);
        let claim = |by: ClaimRequester| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &journal,
                observed,
                Duration::from_secs(5),
                by,
            )
            .expect("claim runs")
        };
        assert_eq!(
            claim(ClaimRequester::Unattended).status,
            ClaimResetStatus::NotClaimed
        );
        assert_eq!(consumes(&count), 0);
        // A person who asks still redeems it.
        assert_eq!(
            claim(ClaimRequester::Person).status,
            ClaimResetStatus::Restored
        );
    }

    // [limit.claim]
    /// A credit that ends soon would be lost. Nobody has seen yet what Codex answers before a
    /// limit is full, so that answer mustn't delay the claim at the limit.
    #[cfg(unix)]
    #[test]
    fn a_credit_is_tried_on_its_last_day_although_usage_is_open() {
        use ClaimResetStatus::{NotClaimed, Restored};
        let now = 1_764_870_000u64;
        for (hours, outcome, status, tried) in [
            (20, "reset", Restored, 1),
            (20, "nothingToReset", NotClaimed, 1),
            (30, "reset", NotClaimed, 0),
        ] {
            let dir = test_dir();
            let (count, journal) = (dir.join("consumed"), dir.join("codex-resets.json"));
            let (before, after) = (now + 6 * DAY_SECS, now + 7 * DAY_SECS);
            let expires = (after + DAY_SECS).to_string();
            let script = flapping_script(&count, before, after, false)
                .replace("0 if consumed else 100", "0 if consumed else 45")
                .replace(
                    "\"ordinaryUsageAllowed\": consumed",
                    "\"ordinaryUsageAllowed\": True",
                )
                .replace("None if consumed else \"rate_limit_reached\"", "None")
                .replace(&expires, &(now + hours * 3_600).to_string())
                .replace(
                    "\"outcome\": \"reset\"",
                    &format!("\"outcome\": \"{outcome}\""),
                );
            let bin = write_mock_codex(&dir, "mock-codex", &script);
            let claim = claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &journal,
                now,
                Duration::from_secs(5),
                ClaimRequester::Unattended,
            )
            .unwrap();
            let seen = (claim.status, consumes(&count));
            assert_eq!(seen, (status, tried), "{outcome}, {hours} hours left");
            let again = automatic_claim_after(&journal, "codex:a").unwrap();
            assert_eq!(again == 0, status == NotClaimed, "{outcome}");
        }
    }

    // [limit.claim] A full five-hour limit alone never uses a reset up.
    #[cfg(unix)]
    #[test]
    fn a_session_keeps_the_credit_at_five_full_hours_and_a_person_may_use_it() {
        let dir = test_dir();
        // The timestamp in a temp path can contain the weekly duration.
        // Changing the duration must leave the mock's counter path intact.
        let counters = dir.join("10080");
        fs::create_dir(&counters).unwrap();
        let count = counters.join("consumed");
        let now = 1_764_870_000u64;
        let script = flapping_window(&count, now + 14_400, now + 18_000, false, 300);
        let bin = write_mock_codex(&dir, "mock-codex", &script);
        let claim = |by: ClaimRequester| {
            claim_codex_reset_sync(
                bin.to_str().unwrap(),
                None,
                "codex:a",
                &dir.join("codex-resets.json"),
                now,
                Duration::from_secs(5),
                by,
            )
            .expect("claim runs")
            .status
        };
        assert_eq!(
            claim(ClaimRequester::Unattended),
            ClaimResetStatus::NotClaimed
        );
        assert_eq!(consumes(&count), 0);
        assert_eq!(claim(ClaimRequester::Person), ClaimResetStatus::Restored);
        assert_eq!(consumes(&count), 1);
    }

    fn window(used: u16, resets: Option<u64>) -> Option<QuotaWindow> {
        Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: resets,
            window_secs: 0,
        })
    }

    fn usage(five_hour: Option<QuotaWindow>, weekly: Option<QuotaWindow>) -> UsageSnapshot {
        UsageSnapshot {
            five_hour,
            weekly,
            ..UsageSnapshot::default()
        }
    }

    // Finding 2. [usage.forecast]
    #[test]
    fn automatic_claims_wait_for_the_restored_window_after_the_cooldown() {
        let dir = test_dir();
        let path = dir.join("codex-resets.json");
        let now = 1_764_870_000;
        let resets = now + DEFAULT_WEEKLY_SECS;
        let mut journal = ResetJournal::default();
        let key = journal.upsert_pending("codex:a", "first", now);
        journal.mark_outcome("codex:a", "first", &key, "restored", Some("reset"), now);
        journal.mark_restored_until(&key, Some(resets));
        journal.save_atomic(&path).unwrap();

        let blocked = |at| automatic_claim_blocked(&path, "codex:a", at);
        assert!(blocked(now + AUTO_CLAIM_COOLDOWN_SECS));
        assert!(blocked(resets - 1));
        assert!(!blocked(resets));
        assert!(!automatic_claim_blocked(&path, "codex:b", now));
    }

    #[test]
    fn a_reset_time_is_kept_only_when_it_is_after_the_claim_and_within_a_week() {
        let now = 1_764_870_000u64;
        let before = usage(window(10_000, Some(now - 10)), None);
        let after = |at: Option<u64>| usage(window(0, at), None);
        assert_eq!(
            restored_until(&before, &after(Some(now + 3_600)), now),
            Some(now + 3_600)
        );
        assert_eq!(
            restored_until(&before, &after(Some(now + RESTORED_UNTIL_MAX_SECS)), now),
            Some(now + RESTORED_UNTIL_MAX_SECS)
        );
        // A weekly window the reset restarts, read a few seconds after the claim began.
        let weekly = now + 7 * 86_400 + 30;
        assert_eq!(
            restored_until(&before, &after(Some(weekly)), now),
            Some(weekly)
        );
        for unusable in [
            Some(now),
            Some(now - 1),
            Some(0),
            Some(now + RESTORED_UNTIL_MAX_SECS + 1),
            Some(now + 8 * 86_400),
            None,
        ] {
            assert_eq!(
                restored_until(&before, &after(unusable), now),
                None,
                "{unusable:?}"
            );
        }
        // Without a usable time, a second unattended claim waits the cooldown, not less.
        let mut journal = ResetJournal::default();
        let key = journal.upsert_pending("codex:a", "c", now);
        journal.mark_outcome("codex:a", "c", &key, "restored", Some("reset"), now);
        journal.mark_restored_until(&key, restored_until(&before, &after(Some(now)), now));
        assert!(journal.spent_on_open_window("codex:a", now + 5));
        assert!(journal.spent_on_open_window("codex:a", now + AUTO_CLAIM_COOLDOWN_SECS - 1));
        // A far time written by anything else is not believed either.
        journal.mark_restored_until(&key, Some(now + 30 * 86_400));
        assert!(!journal.spent_on_open_window("codex:a", now + AUTO_CLAIM_COOLDOWN_SECS));
    }

    #[test]
    fn the_reset_time_is_the_limited_windows_and_else_the_earlier_one() {
        let now = 1_764_870_000u64;
        let (soon, later) = (now + 3_600, now + 3 * 86_400);
        let after = usage(window(0, Some(soon)), window(0, Some(later)));
        let weekly_full = usage(window(4_000, None), window(10_000, None));
        let five_hour_full = usage(window(10_000, None), window(4_000, None));
        let unknown = usage(None, None);
        assert_eq!(restored_until(&weekly_full, &after, now), Some(later));
        assert_eq!(restored_until(&five_hour_full, &after, now), Some(soon));
        assert_eq!(restored_until(&unknown, &after, now), Some(soon));
        // The limited window's time unknown: the earlier of the two.
        let only_five = usage(window(0, Some(soon)), window(0, None));
        assert_eq!(restored_until(&weekly_full, &only_five, now), Some(soon));
    }

    #[test]
    fn a_journal_written_before_reset_times_were_recorded_reads_without_them() {
        let old = r#"{"entries":[{"account_id":"codex:a","credit_id":"c","idempotency_key":"k",
            "status":"restored","created_at_secs":100,"updated_at_secs":100,"outcome":"reset"}]}"#;
        let journal: ResetJournal = serde_json::from_str(old).unwrap();
        assert_eq!(journal.entries[0].restored_until_secs, None);
        // Without a reset time, the unattended cooldown applies.
        assert!(journal.spent_on_open_window("codex:a", 100 + AUTO_CLAIM_COOLDOWN_SECS - 1));
        assert!(!journal.spent_on_open_window("codex:a", 100 + AUTO_CLAIM_COOLDOWN_SECS));
        assert!(!journal.spent_on_open_window("codex:b", 101));
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_claim_codex_reset_no_credit_returns_not_offered() {
        let dir = test_dir();
        let journal_path = dir.join("codex-resets.json");
        let observed = 1_764_870_000u64;

        let script = r#"#!/usr/bin/env python3
import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"id": rid, "result": {"userAgent": "mock-codex"}}
    elif method == "initialized":
        continue
    elif method == "account/read":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"account": {"type": "chatgpt", "email": "seat@example.org"}}}
    elif method == "account/rateLimits/read":
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "ordinaryUsageAllowed": False,
                "rateLimitReachedType": "rate_limit_reached",
                "rateLimitResetCredits": {"availableCount": 0, "credits": []}
            }
        }
    else:
        resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unexpected call"}}
    print(json.dumps(resp), flush=True)
"#;

        let bin = write_mock_codex(&dir, "mock-codex", script);
        let outcome = claim_codex_reset_sync(
            bin.to_str().unwrap(),
            None,
            "codex:empty",
            &journal_path,
            observed,
            Duration::from_secs(5),
            ClaimRequester::Person,
        )
        .expect("claim should return NotOffered");

        assert_eq!(outcome.status, ClaimResetStatus::NotOffered);
        assert_eq!(outcome.idempotency_key, None);
        assert!(!lock_path_for(&journal_path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_claim_codex_reset_reuses_pending_idempotency_key() {
        let dir = test_dir();
        let journal_path = dir.join("codex-resets.json");
        let observed = 1_764_870_000u64;
        let existing_key = "11111111-2222-4333-8444-555555555555";

        let pre_journal = ResetJournal {
            entries: vec![ResetJournalEntry {
                account_id: "codex:retry".to_string(),
                credit_id: "cred-sticky".to_string(),
                idempotency_key: existing_key.to_string(),
                status: "pending".to_string(),
                created_at_secs: observed - 30,
                updated_at_secs: observed - 30,
                outcome: None,
                restored_until_secs: None,
            }],
        };
        pre_journal.save_atomic(&journal_path).unwrap();

        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys

expected_key = {existing_key:?}
consumed = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params", {{}})
    if method == "initialize":
        resp = {{"id": rid, "result": {{"userAgent": "mock-codex"}}}}
    elif method == "initialized":
        continue
    elif method == "account/read":
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{"account": {{"type": "chatgpt", "email": "seat@example.org"}}}}}}
    elif method == "account/rateLimits/read":
        resp = {{
            "jsonrpc": "2.0",
            "id": rid,
            "result": {{
                "ordinaryUsageAllowed": consumed,
                "rateLimitReachedType": None if consumed else "rate_limit_reached",
                "rateLimits": {{"primary": {{"usedPercent": 0 if consumed else 100, "windowDurationMins": 300, "resetsAt": {credit_exp}}}}},
                "rateLimitResetCredits": {{
                    "availableCount": 0 if consumed else 1,
                    "credits": [] if consumed else [
                        {{
                            "creditId": "cred-sticky",
                            "status": "available",
                            "resetType": "codexRateLimits",
                            "expiresAt": {credit_exp}
                        }}
                    ]
                }}
            }}
        }}
    elif method == "account/rateLimitResetCredit/consume":
        assert params.get("idempotencyKey") == expected_key, f"wrong key: {{params}}"
        assert params.get("creditId") == "cred-sticky"
        consumed = True
        resp = {{"jsonrpc": "2.0", "id": rid, "result": {{"outcome": "alreadyRedeemed"}}}}
    else:
        resp = {{"jsonrpc": "2.0", "id": rid, "error": {{"code": -32601, "message": "unknown"}}}}
    print(json.dumps(resp), flush=True)
"#,
            existing_key = existing_key,
            credit_exp = observed + 3600,
        );

        let bin = write_mock_codex(&dir, "mock-codex", &script);
        let outcome = claim_codex_reset_sync(
            bin.to_str().unwrap(),
            None,
            "codex:retry",
            &journal_path,
            observed,
            Duration::from_secs(5),
            ClaimRequester::Person,
        )
        .expect("retry claim should succeed");

        assert_eq!(outcome.status, ClaimResetStatus::Restored);
        assert_eq!(outcome.idempotency_key.as_deref(), Some(existing_key));

        let journal = ResetJournal::load(&journal_path).expect("load journal");
        assert_eq!(journal.entries.len(), 1);
        assert_eq!(journal.entries[0].idempotency_key, existing_key);
        assert_eq!(journal.entries[0].status, "restored");
        assert_eq!(
            journal.entries[0].outcome.as_deref(),
            Some("alreadyRedeemed")
        );
    }

    proptest! {
        /// A claim at or after the reset time of the window a credit opened is never
        /// refused by the rule for that window; nor, whatever time the journal holds, is
        /// one after both that time and the cooldown.
        #[test]
        fn a_claim_after_the_restored_window_resets_is_never_refused(
            ahead in 1u64..=RESTORED_UNTIL_MAX_SECS,
            any_until in 0u64..u64::MAX / 2,
            later in 0u64..1_000_000_000,
            updated in 0u64..u64::MAX / 4,
            status in prop::sample::select(vec!["restored", "not_claimed", "pending"]),
        ) {
            let journal = ResetJournal {
                entries: vec![ResetJournalEntry {
                    account_id: "codex:a".into(),
                    credit_id: "c".into(),
                    idempotency_key: "k".into(),
                    status: status.into(),
                    created_at_secs: updated,
                    updated_at_secs: updated,
                    outcome: Some("reset".into()),
                    restored_until_secs: Some(updated + ahead),
                }],
            };
            prop_assert!(!journal.spent_on_open_window("codex:a", updated + ahead + later));
            let mut journal = journal;
            journal.entries[0].restored_until_secs = Some(any_until);
            let after_both = any_until.max(updated + AUTO_CLAIM_COOLDOWN_SECS) + later;
            prop_assert!(!journal.spent_on_open_window("codex:a", after_both));
        }
    }

    proptest! {
        #[test]
        fn parse_rate_limits_never_panics_and_clamps_basis_points(
            observed in 0u64..2_000_000_000u64,
            primary_pct in -500.0f64..500.0f64,
            secondary_pct in -500.0f64..500.0f64,
            primary_mins in 0u64..100_000u64,
            secondary_mins in 0u64..100_000u64,
            ordinary_allowed in any::<bool>(),
            reached in any::<bool>(),
            credits in proptest::collection::vec(
                (
                    "[a-z0-9_-]{0,12}",
                    prop_oneof![Just("available"), Just("redeemed"), Just("expired")],
                    prop_oneof![Just("codexRateLimits"), Just("other")],
                    proptest::option::of(0u64..2_000_000_000u64),
                ),
                0..16
            )
        ) {
            let credit_values: Vec<Value> = credits
                .into_iter()
                .map(|(id, status, reset_type, exp)| {
                    let mut obj = serde_json::Map::new();
                    obj.insert("creditId".to_string(), json!(id));
                    obj.insert("status".to_string(), json!(status));
                    obj.insert("resetType".to_string(), json!(reset_type));
                    if let Some(e) = exp {
                        obj.insert("expiresAt".to_string(), json!(e));
                    }
                    Value::Object(obj)
                })
                .collect();

            let payload = json!({
                "ordinaryUsageAllowed": ordinary_allowed,
                "rateLimitReachedType": if reached { Value::String("rate_limit_reached".to_string()) } else { Value::Null },
                "rateLimitsByLimitId": {
                    "codex": {
                        "primary": {
                            "usedPercent": primary_pct,
                            "windowDurationMins": primary_mins,
                        },
                        "secondary": {
                            "usedPercent": secondary_pct,
                            "windowDurationMins": secondary_mins,
                        }
                    }
                },
                "rateLimitResetCredits": {
                    "availableCount": credit_values.len(),
                    "credits": credit_values,
                }
            });

            let reading = parse_rate_limits_response(&payload, observed).unwrap();
            if let Some(w) = &reading.usage.five_hour {
                prop_assert!(w.used.0 <= BasisPoints::FULL.0);
            }
            if let Some(w) = &reading.usage.weekly {
                prop_assert!(w.used.0 <= BasisPoints::FULL.0);
            }
            prop_assert_eq!(reading.rate_limit_reached, reached || !ordinary_allowed);
            prop_assert_eq!(
                reading.usage.earned_reset_available,
                !reading.available_credits.is_empty() && (reached || !ordinary_allowed)
            );
            for credit in &reading.available_credits {
                prop_assert!(!credit.credit_id.is_empty());
                if let Some(exp) = credit.expires_at_secs {
                    prop_assert!(exp > observed);
                }
            }
            for pair in reading.available_credits.windows(2) {
                let ordered = match (pair[0].expires_at_secs, pair[1].expires_at_secs) {
                    (Some(a), Some(b)) => a <= b,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => pair[0].credit_id <= pair[1].credit_id,
                };
                prop_assert!(ordered);
            }
        }
    }
}

// [missions.reserve] An ordinary CLI probe and the summary reader must
// agree about paid credits. Reloading the response cannot grant permission.
#[test]
fn optional_work_needs_a_native_subscription_without_paid_credits() {
    let report = json!({"rateLimits":{
        "primary":{"usedPercent":24,"windowDurationMins":300,"resetsAt":15000},
        "secondary":{"usedPercent":32,"windowDurationMins":10080,"resetsAt":600000}
    }});
    let parse = |r: &Value| parse_rate_limits_response(r, 1000).unwrap();
    let admitted = parse(&report);
    assert!(admitted.included_only && !admitted.verified_chatgpt);
    let saved = serde_json::to_value(&admitted).unwrap();
    assert!(saved.get("included_only").is_none());
    let old: CodexRateLimitsReading = serde_json::from_value(saved).unwrap();
    assert!(!old.included_only);
    for balance in [
        json!({"hasCredits":true,"unlimited":false,"balance":"2"}),
        json!({"hasCredits":false,"unlimited":true}),
        json!({"hasCredits":false,"unlimited":false,"balance":"0.01"}),
        json!({"hasCredits":false}),
        json!(true),
    ] {
        for at in ["", "/rateLimits", "/rateLimitsByLimitId/codex"] {
            let mut raw = report.clone();
            raw["rateLimitsByLimitId"] = json!({"codex":raw["rateLimits"]});
            raw.pointer_mut(at).unwrap()["credits"] = balance.clone();
            assert!(!parse(&raw).included_only, "{at} {balance}");
        }
    }
}

#[test]
fn summary_meter_requires_complete_dated_windows_even_when_only_the_weekly_bar_exists() {
    let mut limits = json!({"rateLimits":{"planType":"pro","primary":{"usedPercent":24.0,"windowDurationMins":10080,"resetsAt":600000},"secondary":null}});
    let check = |row: &Value| complete_summary_meter(row, 1000);
    let ok = |row: &Value| check(row).is_ok();
    assert!(ok(&limits));
    // Earned reset credits are never used by the helper and are unrelated
    // to an automatic draw from the account's pay-as-you-go balance.
    limits["rateLimitResetCredits"] = json!({"credits":[{"creditId":"unused"}]});
    limits["rateLimits"]["credits"] =
        json!({"hasCredits":false,"unlimited":false,"balance":"0.00"});
    assert!(ok(&limits));
    for value in [
        json!({"hasCredits":true,"unlimited":false}),
        json!({"hasCredits":false,"unlimited":true}),
        json!({"hasCredits":false,"unlimited":false,"balance":"0.01"}),
        json!({"hasCredits":false,"unlimited":false,"balance":"unexpected"}),
        json!({"hasCredits":false}),
        json!(false),
    ] {
        let mut bad = limits.clone();
        bad["rateLimits"]["credits"] = value.clone();
        assert_eq!(check(&bad), Err(PAID_CREDITS));
        bad["rateLimitsByLimitId"]["codex"] = limits["rateLimits"].clone();
        assert_eq!(check(&bad), Err(PAID_CREDITS));
        bad["rateLimits"] = limits["rateLimits"].clone();
        bad["rateLimitsByLimitId"]["codex"]["credits"] = value;
        assert_eq!(check(&bad), Err(PAID_CREDITS));
        // This login reached a limit, or Vapor can't tell. That comes first.
        let incomplete = Err("Incomplete Codex summary meter");
        for (key, stop) in [
            ("allowed", json!(false)),
            ("ordinaryUsageAllowed", json!(false)),
            ("rateLimitReachedType", json!("rate_limit_reached")),
        ] {
            for part in ["", "/rateLimits", "/rateLimitsByLimitId/codex"] {
                let mut stopped = bad.clone();
                stopped.pointer_mut(part).unwrap()[key] = stop.clone();
                assert_eq!(check(&stopped), incomplete, "{part}/{key}");
            }
        }
        bad["rateLimitsByLimitId"] = json!({"codex":{"credits":false}});
        assert_eq!(check(&bad), incomplete);
    }
    for key in ["usedPercent", "resetsAt", "windowDurationMins"] {
        let mut missing = limits.clone();
        missing["rateLimits"]["primary"][key] = Value::Null;
        assert!(!ok(&missing));
    }
    for (key, bad) in [
        ("usedPercent", json!(-1)),
        ("resetsAt", json!(1000)),
        ("windowDurationMins", json!(300)),
    ] {
        let mut changed = limits.clone();
        changed["rateLimits"]["primary"][key] = bad;
        assert!(!ok(&changed));
    }
    limits["rateLimits"]["secondary"] = limits["rateLimits"]["primary"].clone();
    assert!(!ok(&limits));
    limits["rateLimits"]["primary"] =
        json!({"usedPercent":15.0,"windowDurationMins":300,"resetsAt":1700});
    assert!(ok(&limits));
    limits["ordinaryUsageAllowed"] = json!(false);
    assert!(!ok(&limits));
}
