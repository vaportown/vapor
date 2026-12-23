// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private, passive Trail observations. The daemon never copies transcript content.
#[path = "trail_revisions.rs"]
pub(crate) mod revisions;

use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::process::Command;
use vapor_proto::{AccountRecord, ProviderKind, QuotaWindow};
use vapor_providers::claude_usage::SummaryWindows;
use vapor_providers::trail::{account_key, claude_plan, executable_path, provider};

/// The ID that Trail gives a conversation. A session keeps its own when the conversation
/// changes.
pub(crate) fn trail_session_id(provider: &str, native: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    if !matches!(provider, "claude" | "codex" | "antigravity")
        || !vapor_proto::is_conversation_id(native)
    {
        return None;
    }
    let hash = format!("{:x}", Sha256::digest(format!("{provider}:{native}")));
    Some(format!("{provider}:{}", &hash[..24]))
}

#[test]
fn a_conversation_has_the_id_that_trail_gives_it() {
    let native = "11111111-1111-1111-1111-111111111111";
    for (provider, native, id) in [
        ("codex", native, Some("codex:22635b11502532f4bbc60355")),
        ("claude", native, Some("claude:82ad9c90e8efc1122ff0194a")),
        (
            "antigravity",
            native,
            Some("antigravity:ae0a806e592265ccb592c316"),
        ),
        (
            "codex",
            "22222222-2222-2222-2222-222222222222",
            Some("codex:be091036101ef54cb90cfb22"),
        ),
        ("other", native, None),
        ("codex", "bad", None),
    ] {
        assert_eq!(trail_session_id(provider, native).as_deref(), id);
    }
}

/// Only for excerpts from a verified exchange. Preserve the original reply
/// and the summary helper input, even when a terminal cannot show the media.
pub(crate) fn prefer_attachment_caption(sid: &str, reply: &str, has_attachments: bool) -> bool {
    let text = reply.trim();
    has_attachments
        && (text.is_empty() || (sid.starts_with("codex:") && text == "Unable to render here."))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub key: String,
    pub plan: Option<String>,
}

impl Identity {
    pub(crate) fn new(kind: ProviderKind, subject: &str, plan: Option<&str>) -> Option<Self> {
        let subject = subject.trim();
        if subject.is_empty() || subject.len() > 1024 {
            return None;
        }
        Self::from_key(account_key(kind, subject), plan)
    }

    pub(crate) fn from_key(key: String, plan: Option<&str>) -> Option<Self> {
        if !vapor_providers::trail::valid_account_key(&key) {
            return None;
        }
        let plan = plan
            .filter(|x| {
                !x.is_empty()
                    && x.len() < 80
                    && x.bytes().all(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, b' ' | b'-' | b'_' | b'.' | b'(' | b')')
                    })
            })
            .map(str::to_owned);
        Some(Self { key, plan })
    }
}

pub(crate) fn codex_identity(
    reading: &vapor_providers::codex_rpc::CodexRateLimitsReading,
) -> Option<Identity> {
    let subject = vapor_providers::trail::codex_subject(reading)?;
    Identity::new(ProviderKind::Codex, &subject, reading.plan.as_deref())
}

/// `claude auth status` takes a second, and up to seven on a Mac that builds and tests in
/// other windows.
const STATUS_WITHIN: Duration = Duration::from_secs(15);

pub(crate) async fn claude_status(bin: &str, profile: &Path) -> Option<Value> {
    let bin = bin.to_owned();
    let path = profile.to_owned();
    crate::blocking::run(move || vapor_providers::claude_auth::status(&bin, &path, STATUS_WITHIN))
        .await
        .ok()
        .flatten()
}

/// The sign-in of the profile a Claude harness with no directory uses.
pub(crate) async fn claude_default_status(bin: &str) -> Option<Value> {
    let bin = bin.to_owned();
    crate::blocking::run(move || vapor_providers::claude_auth::default_status(&bin, STATUS_WITHIN))
        .await
        .ok()
        .flatten()
}

pub(crate) fn claude_identity(status: &Value, profile: &Path) -> Option<Identity> {
    let seat = vapor_providers::trail::claude_subject(status, profile)?;
    Identity::new(ProviderKind::Claude, &seat, claude_plan(status))
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    #[test]
    fn native_max_tiers_refine_only_the_matching_subscription_family() {
        for tier in ["max_5x", "max_20x"] {
            let status = serde_json::json!({"subscriptionType":"max","planTier":tier});
            assert_eq!(claude_plan(&status), Some(tier));
        }
        for status in [
            serde_json::json!({"subscriptionType":"pro","planTier":"max_20x"}),
            serde_json::json!({"subscriptionType":"pro"}),
        ] {
            assert_eq!(claude_plan(&status), Some("pro"));
        }
        assert_eq!(
            claude_plan(&serde_json::json!({"planTier":"max_20x"})),
            None
        );
    }
}

pub(crate) fn agy_identity(raw: &str) -> Option<Identity> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let data = v
        .pointer("/command/data")
        .or_else(|| v.get("data"))
        .unwrap_or(&v);
    let user = data
        .get("accountId")
        .or_else(|| data.pointer("/account/id"))?
        .as_str()?;
    Identity::new(
        ProviderKind::Antigravity,
        user,
        data.get("plan").and_then(Value::as_str),
    )
}

pub(crate) async fn record(path: &Path, account: &AccountRecord, identity: &Identity) -> bool {
    let Some(usage) = &account.usage else {
        return false;
    };
    let mut meters: Vec<(String, &QuotaWindow)> = Vec::new();
    // AGY's top-level windows are derived maxima across groups and may change subject.
    if account.provider != ProviderKind::Antigravity {
        if let Some(w) = &usage.five_hour {
            meters.push(("primary".into(), w));
        }
        if let Some(w) = &usage.weekly {
            meters.push(("weekly".into(), w));
        }
    }
    for group in &usage.groups {
        let name = &group.name;
        if name.is_empty()
            || name.len() > 80
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            continue;
        }
        if let Some(w) = &group.five_hour {
            meters.push((format!("group-{name}-primary"), w));
        }
        if let Some(w) = &group.weekly {
            meters.push((format!("group-{name}-weekly"), w));
        }
    }
    let rows: Vec<_> = meters.into_iter().filter_map(|(bucket, w)| {
        let reset = w.resets_at_secs.filter(|&t| t > usage.observed_at_secs)?;
        Some(serde_json::json!({"account":identity.key, "provider":provider(account.provider),
            "bucket":bucket, "at":usage.observed_at_secs, "used":f64::from(w.used.0) / 100.0, "reset":reset,
            "plan":identity.plan}))
    }).collect();
    if rows.is_empty() {
        return false;
    }
    let write = async {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new(path)
            .arg("meter-batch")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let data = serde_json::to_vec(&rows)?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing Trail stdin"))?;
        input.write_all(&data).await?;
        drop(input);
        child.wait().await
    };
    let result = tokio::time::timeout(Duration::from_secs(5), write).await;
    if matches!(result, Ok(Ok(status)) if status.success()) {
        true
    } else {
        eprintln!("vapord: Trail could not store local quota observations");
        false
    }
}

pub(crate) fn executable() -> Option<std::path::PathBuf> {
    executable_path().ok()
}

/// Evidence to compare before and after a capacity forecast.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Capacity {
    pub identity: Identity,
    pub at: u64,
    pub revision: u64,
    pub windows: Option<SummaryWindows>,
    pub idle: Vec<crate::session_approval::input::IdlePrompt>,
}

#[derive(Clone)]
pub(crate) struct Binding {
    pub plan: Option<String>,
    pub summary_windows: Option<SummaryWindows>,
    pub originating_host: Option<vapor_proto::HostId>,
    pub runway: Option<Value>,
    pub key: String,
    pub profile_key: Option<String>,
    pub at: u64,
    pub pinned_host: Option<vapor_proto::HostId>,
    pub revision: u64,
    pub profile: Option<String>,
    pub provider: ProviderKind,
}

impl Binding {
    pub fn capacity(&self) -> Capacity {
        Capacity {
            identity: Identity {
                key: self.key.clone(),
                plan: self.plan.clone(),
            },
            at: self.at,
            revision: self.revision,
            windows: self.summary_windows,
            idle: Vec::new(),
        }
    }

    pub fn from_meter(account: &AccountRecord, key: String, revision: u64) -> Option<Self> {
        Some(Self {
            key,
            plan: None,
            summary_windows: None,
            at: account.usage.as_ref()?.observed_at_secs,
            revision,
            runway: None,
            profile_key: account
                .config_dir
                .as_deref()
                .and_then(|dir| vapor_providers::trail::profile_key(Path::new(dir))),
            profile: account.config_dir.clone(),
            provider: account.provider,
            originating_host: account.host_id.clone(),
            pinned_host: account.pinned_host.clone(),
        })
    }

    pub fn current(&self, account: &AccountRecord, now: u64) -> Option<&Self> {
        (self.provider == account.provider
            && account.config_dir == self.profile
            && self.profile_key
                == account
                    .config_dir
                    .as_deref()
                    .and_then(|s| vapor_providers::trail::profile_key(Path::new(s)))
            && self.originating_host == account.host_id
            && self.pinned_host == account.pinned_host
            && account
                .usage
                .as_ref()
                .is_some_and(|u| u.observed_at_secs == self.at)
            && self.at <= now
            && now - self.at <= 900)
            .then_some(self)
    }
}

pub(crate) fn local_enrollment(account: &AccountRecord, host: &vapor_proto::HostId) -> bool {
    vapor_providers::host_identity::local_enrollment(
        account,
        Some(host),
        &crate::state::local_hostname(),
    )
}

pub(crate) fn local_ready(account: &AccountRecord, host: &vapor_proto::HostId, now: u64) -> bool {
    local_enrollment(account, host)
        && vapor_core::ranking::is_account_eligible(
            account,
            account.pinned_host.as_ref().unwrap_or(host),
            &[],
            false,
            now,
        )
}

pub(crate) async fn advise(
    accounts: &[AccountRecord],
    bindings: &std::collections::HashMap<vapor_proto::AccountId, Binding>,
    host: &vapor_proto::HostId,
    kind: ProviderKind,
    now: u64,
    fuel: f64,
    model: Option<&str>,
) -> Value {
    let executable = executable();
    let mut seen = std::collections::BTreeSet::new();
    let mut keys = Vec::new();
    for account in vapor_core::rank_accounts(accounts, now) {
        if account.provider != kind
            || !local_enrollment(account, host)
            || !vapor_core::ranking::is_account_eligible(
                account,
                account.pinned_host.as_ref().unwrap_or(host),
                &[],
                false,
                now,
            )
        {
            continue;
        }
        let key = bindings
            .get(&account.id)
            .and_then(|b| b.current(account, now))
            .map(|b| b.key.clone());
        if key.as_ref().is_none_or(|k| seen.insert(k.clone())) {
            keys.push(key);
        }
    }
    use futures_util::{StreamExt, stream};
    let path = executable.as_deref();
    let candidates: Vec<_> = stream::iter(keys)
        .map(|key| async move {
            let forecast = match (key.as_deref(), path) {
                (Some(k), Some(path)) => forecast(path, k, Some(fuel), model).await,
                _ => None,
            };
            let fit = forecast
                .as_ref()
                .and_then(|v| v.get("fit"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            serde_json::json!({"account":key,"fit":fit,"forecast":forecast})
        })
        .buffered(4)
        .collect()
        .await;
    let recommended = candidates
        .iter()
        .find(|c| c["fit"] == "yes")
        .map(|c| &c["account"]);
    serde_json::json!({"mode":"shadow", "scope":"standard-text","model":model, "provider":provider(kind), "fuel":fuel,
        "recommended":recommended, "candidates":candidates})
}

pub(crate) async fn forecast(
    path: &Path,
    key: &str,
    fuel: Option<f64>,
    model: Option<&str>,
) -> Option<Value> {
    forecast_with_timeout(path, key, fuel, model, Duration::from_secs(3)).await
}

pub(crate) async fn forecast_with_timeout(
    path: &Path,
    key: &str,
    fuel: Option<f64>,
    model: Option<&str>,
    timeout: Duration,
) -> Option<Value> {
    let mut command = Command::new(path);
    command.args(["forecast", "--account", key]);
    if let Some(fuel) = fuel {
        command.args(["--fuel", &fuel.to_string()]);
    }
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    let output = tokio::time::timeout(
        timeout,
        command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&output.stdout).ok()?;
    (value.get("account")?.as_str()? == key).then_some(value)
}

/// The account-granularity UI reports only the earliest measurable ordinary meter.
/// Model-scoped allocations remain in the full local forecast.
pub(crate) fn runway(report: &Value) -> Option<Value> {
    let mut candidates = Vec::new();
    for row in report["buckets"].as_array()? {
        if row["stale"] != false || row["historical_plan"] == true {
            continue;
        }
        let bucket = row["bucket"].as_str()?;
        if !matches!(bucket, "primary" | "weekly") {
            continue;
        }
        let Some(range) = row["clock_hours_range"].as_array() else {
            continue;
        };
        let (Some(low), Some(high)) = (
            range.first().and_then(Value::as_f64),
            range.get(1).and_then(Value::as_f64),
        ) else {
            continue;
        };
        let (Some(at), Some(reset)) = (row["observed_at"].as_u64(), row["resets_at"].as_u64())
        else {
            continue;
        };
        if !(0.0..=high).contains(&low) || reset <= at {
            continue;
        }
        let resets_first = low * 3600.0 >= (reset - at) as f64;
        candidates.push((resets_first,low,serde_json::json!({
            "bucket":bucket, "hours":[low,high], "observed_at":at, "resets_at":reset, "reset_first":resets_first
        })));
    }
    candidates
        .into_iter()
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|r| r.2)
}
