// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local best-effort usage prober for `vapord` (`POST /v1/probe`).
//!
//! - For [`ProviderKind::Antigravity`]: runs `agy usage --json` with a 15-second timeout
//!   and `AGY_CLI_DISABLE_AUTO_UPDATE=true`, parsing output via
//!   [`vapor_providers::antigravity::parse_agy_usage_json`].
//! - For [`ProviderKind::Claude`]: runs native zero-turn `/usage` probing via
//!   [`vapor_providers::claude_usage::probe_claude_usage_sync`] (15s timeout), falling
//!   back to `<home_dir>/.config/vapor/usage.json` if the native probe fails.
//! - For [`ProviderKind::Codex`]: runs native `app-server` JSON-RPC probing via
//!   [`vapor_providers::codex_rpc::probe_codex_usage_sync`] (15s timeout), falling
//!   back to `<home_dir>/.config/vapor/usage.json` if the native probe fails.

use crate::trail::Identity;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use tokio::task::JoinSet;
use vapor_proto::{AccountRecord, BasisPoints, ProviderKind, QuotaWindow, UsageSnapshot};
use vapor_providers::antigravity::{
    FIVE_HOUR_WINDOW_SECS, WEEKLY_WINDOW_SECS, parse_agy_usage_json,
};
use vapor_providers::claude_reset::{
    ClaudeResetCheckOutcome, check_claude_reset_via_browser, resolve_browser_token,
    resolve_browser_url,
};
use vapor_providers::claude_usage::{is_weekly_reset_candidate, probe_claude_usage_sync};
use vapor_providers::codex_rpc::probe_codex_usage_sync;

const AGY_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const NATIVE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const CLAUDE_BROWSER_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const CLAUDE_RESET_CACHE_TTL_OFFER_SECS: u64 = 300;
const CLAUDE_RESET_CACHE_TTL_NEGATIVE_SECS: u64 = 900;
const CLAUDE_RESET_CACHE_TTL_NOT_CONNECTED_SECS: u64 = 60;

#[derive(Debug, Clone)]
struct CachedClaudeResetCheck {
    offer_ready: bool,
    checked_at_secs: u64,
    ttl_secs: u64,
}

/// Browser cookies and CLI credentials can change independently of a pool label or ID.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClaudeResetPayer {
    pub key: String,
    pub email: String,
}

pub(crate) fn claude_reset_payer(status: &Value, profile: &Path) -> Option<ClaudeResetPayer> {
    let identity = crate::trail::claude_identity(status, profile)?;
    let email = status["email"].as_str()?.trim();
    let (name, domain) = email.split_once('@')?;
    if name.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.len() > 254
        || email.bytes().any(|c| !c.is_ascii_graphic())
    {
        return None;
    }
    Some(ClaudeResetPayer {
        key: identity.key,
        email: email.to_ascii_lowercase(),
    })
}

struct ClaudeResetSlot {
    payer_key: String,
    resets_at_secs: Option<u64>,
    reading: OnceLock<CachedClaudeResetCheck>,
}

type ResetCache = HashMap<String, Arc<ClaudeResetSlot>>;

fn claude_reset_cache() -> &'static Mutex<ResetCache> {
    static CACHE: OnceLock<Mutex<ResetCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears any cached `vapor-browser` reset-offer verification for `account_id`
/// (e.g. immediately after a claim attempt, browser sign-in, or account removal).
pub fn invalidate_claude_reset_cache(account_id: &str) {
    if let Ok(mut guard) = claude_reset_cache().lock() {
        guard.remove(account_id);
    }
}

/// Clears cached negative (`offer_ready == false`) verification results so an explicit
/// user-initiated `POST /v1/probe` immediately re-checks `claude.ai/settings/usage`
/// (for example, right after signing in via `Connect claude.ai…`).
pub fn invalidate_negative_claude_reset_caches() {
    if let Ok(mut guard) = claude_reset_cache().lock() {
        guard.retain(|_, slot| slot.reading.get().is_some_and(|r| r.offer_ready));
    }
}

/// Probes local usage for enrolled accounts and returns only the accounts whose usage
/// snapshot was updated.
pub async fn probe_local_usage(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
) -> Vec<AccountRecord> {
    let agy_bin = resolve_agy_bin();
    let claude_bin = resolve_claude_bin();
    let codex_bin = resolve_codex_bin();
    probe_local_usage_with_bins(
        accounts,
        home_dir,
        now_secs,
        &agy_bin,
        &claude_bin,
        &codex_bin,
    )
    .await
}

/// Probes local usage using explicit binary paths for Antigravity, Claude, and Codex.
///
/// Per-account CLI/RPC probes run concurrently so total latency is bounded by the
/// slowest single probe rather than summing across all enrolled accounts.
pub async fn probe_local_usage_with_bins(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
    agy_bin: &str,
    claude_bin: &str,
    codex_bin: &str,
) -> Vec<AccountRecord> {
    probe_observations(
        accounts, home_dir, now_secs, agy_bin, claude_bin, codex_bin, false,
    )
    .await
    .updated
    .into_iter()
    .map(|(account, ..)| account)
    .collect()
}

/// What one probe pass read of each local Claude profile's sign-in: the harness and
/// when its sign-in expires, or `None` when it is signed out or does not say.
pub(crate) type LoginReadings = Vec<(vapor_proto::AccountId, Option<u64>)>;

/// Outcome of one harness usage probe for diagnostics and health reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeOutcome {
    pub account_id: vapor_proto::AccountId,
    pub observed_at_secs: u64,
    pub error: Option<String>,
}

/// Combined result of one local usage probe pass.
pub(crate) struct ProbePass {
    pub updated: Vec<(AccountRecord, Option<Identity>, bool)>,
    pub logins: LoginReadings,
    pub codex_displays: Vec<vapor_providers::native_codex_display::NativeCodexDisplay>,
    pub outcomes: Vec<ProbeOutcome>,
}

/// Only native evidence can link a reading to a billing identity. The legacy capacity
/// file remains useful to the pool but cannot bind Trail meters to a signed-in seat.
pub(crate) async fn probe_observations(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
    agy_bin: &str,
    claude_bin: &str,
    codex_bin: &str,
    collect_identity: bool,
) -> ProbePass {
    if accounts.is_empty() {
        return ProbePass {
            updated: Vec::new(),
            logins: Vec::new(),
            codex_displays: Vec::new(),
            outcomes: Vec::new(),
        };
    }
    let logins: Arc<Mutex<LoginReadings>> = Arc::default();
    let codex_displays: Arc<Mutex<Vec<vapor_providers::native_codex_display::NativeCodexDisplay>>> =
        Arc::default();
    let outcomes: Arc<Mutex<Vec<ProbeOutcome>>> = Arc::default();
    let capacity = Arc::new(load_vapor_usage_json(home_dir));
    let mut jobs = JoinSet::new();
    let agy_count = accounts
        .iter()
        .filter(|a| a.provider == ProviderKind::Antigravity)
        .count();
    for (idx, account) in accounts.iter().cloned().enumerate() {
        if vapor_providers::onboarding::is_retired_managed_codex(&account) {
            continue;
        }
        let fallback = Arc::clone(&capacity);
        let bin = match account.provider {
            ProviderKind::Claude => claude_bin,
            ProviderKind::Codex => codex_bin,
            // agy usage has a single process-global login. Probe either the lone
            // legacy antigravity:local row or the explicitly Active exclusive-slot harness.
            ProviderKind::Antigravity
                if (agy_count == 1 && account.id.0 == "antigravity:local")
                    || vapor_proto::ExclusiveSlotMeta::from_record(&account).is_some_and(
                        |meta| meta.state == vapor_proto::ExclusiveSlotState::Active,
                    ) =>
            {
                agy_bin
            }
            ProviderKind::Antigravity => continue,
        }
        .to_owned();
        let unique_profile = account.config_dir.as_ref().is_some_and(|dir| {
            accounts
                .iter()
                .filter(|a| a.provider == account.provider && a.config_dir.as_ref() == Some(dir))
                .count()
                == 1
        });
        let local_claude =
            vapor_providers::claude_auth::enrolled_profile(&account, home_dir).is_some();
        let logins = Arc::clone(&logins);
        let codex_displays = Arc::clone(&codex_displays);
        let outcomes = Arc::clone(&outcomes);
        jobs.spawn(async move {
            let mut account = account;
            let mut readiness_changed = false;
            let mut reset_payer = None;
            let profile = account.config_dir.as_deref().map(Path::new);
            let mut probe_error: Option<String> = None;
            let observed = match account.provider {
                ProviderKind::Claude => {
                    use vapor_proto::AccountReadiness;
                    use vapor_providers::claude_auth;
                    let scope = profile.filter(|p| {
                        local_claude || (unique_profile && p.is_absolute() && p.is_dir())
                    });
                    let before = match scope {
                        Some(path) => crate::trail::claude_status(&bin, path).await,
                        None => None,
                    };
                    if scope.is_some() && before.is_none() {
                        probe_error = Some("claude auth status unavailable or timed out".into());
                    }
                    // Only a profile one harness owns can say whose sign-in expires.
                    if unique_profile && let Some(status) = before.as_ref() {
                        logins.lock().unwrap_or_else(|e| e.into_inner()).push((
                            account.id.clone(),
                            vapor_providers::claude_login::expires_at(status),
                        ));
                    }
                    let mut observed = claude_auth::readiness(before.as_ref());
                    let mut usage = None;
                    let mut identity = None;
                    let mut discard = local_claude && observed == AccountReadiness::SignedOut;
                    let readiness = vapor_core::lease::provider_readiness(&account);
                    if local_claude
                        && observed == claude_auth::unverified()
                        && (*readiness == AccountReadiness::SignedOut
                            || *readiness == claude_auth::unverified())
                    {
                        outcomes.lock().unwrap_or_else(|e| e.into_inner()).push(
                            ProbeOutcome {
                                account_id: account.id.clone(),
                                observed_at_secs: now_secs,
                                error: probe_error,
                            },
                        );
                        return None;
                    }
                    if !discard {
                        match probe_claude_usage_native(
                            &bin,
                            account.config_dir.as_deref(),
                            now_secs,
                        )
                        .await
                        {
                            Ok(snap) => {
                                usage = Some(snap);
                                probe_error = None;
                            }
                            Err(err) => {
                                if probe_error.is_none() {
                                    probe_error = Some(err);
                                }
                            }
                        }
                        if let Some(path) = scope
                            && usage.is_some()
                            && before.is_some()
                        {
                            let after = crate::trail::claude_status(&bin, path).await;
                            observed = claude_auth::readiness(after.as_ref());
                            let (Some(a), Some(b)) = (before.as_ref(), after.as_ref()) else {
                                // An interrupted bracket cannot establish the payer of this meter.
                                outcomes.lock().unwrap_or_else(|e| e.into_inner()).push(
                                    ProbeOutcome {
                                        account_id: account.id.clone(),
                                        observed_at_secs: now_secs,
                                        error: Some(
                                            "claude auth status unavailable after usage probe"
                                                .into(),
                                        ),
                                    },
                                );
                                return None;
                            };
                            discard = observed == AccountReadiness::SignedOut
                                || ["accountId", "orgId", "email", "authMethod", "apiProvider"]
                                    .iter()
                                    .any(|key| a[key] != b[key]);
                            if !discard && unique_profile {
                                reset_payer = claude_reset_payer(a, path).filter(|initial| {
                                    claude_reset_payer(b, path).as_ref() == Some(initial)
                                });
                            }
                            if !discard && collect_identity && unique_profile {
                                identity = crate::trail::claude_identity(a, path).filter(|first| {
                                    Some(first) == crate::trail::claude_identity(b, path).as_ref()
                                });
                            }
                        }
                    }
                    if local_claude && let Some(next) = claude_auth::updated(&readiness, &observed)
                    {
                        account.readiness = next;
                        readiness_changed = true;
                    }
                    // A cached historical meter cannot justify a restored login.
                    if discard && !local_claude {
                        // An independently managed row keeps its previous operator-owned state.
                        outcomes.lock().unwrap_or_else(|e| e.into_inner()).push(
                            ProbeOutcome {
                                account_id: account.id.clone(),
                                observed_at_secs: now_secs,
                                error: None,
                            },
                        );
                        return None;
                    }
                    if discard || (readiness_changed && usage.is_none()) {
                        let had_usage = account.usage.take().is_some();
                        invalidate_claude_reset_cache(&account.id.0);
                        outcomes.lock().unwrap_or_else(|e| e.into_inner()).push(
                            ProbeOutcome {
                                account_id: account.id.clone(),
                                observed_at_secs: now_secs,
                                error: if discard { None } else { probe_error },
                            },
                        );
                        return (readiness_changed || had_usage)
                            .then_some((idx, account, None, false));
                    }
                    usage.map(|u| (u, identity))
                }
                ProviderKind::Codex => {
                    let pre_stamp = profile
                        .and_then(vapor_providers::native_codex_display::ProfileStamp::read);
                    match probe_codex_usage_native(&bin, account.config_dir.as_deref(), now_secs)
                        .await
                    {
                        Ok(mut r) => {
                            if r.verified_chatgpt
                                && let Some(stamp) = pre_stamp
                                && let Some(email) = r.email.clone()
                                && let Some(display) =
                                    vapor_providers::native_codex_display::NativeCodexDisplay::capture_from_probe(
                                        &account,
                                        stamp,
                                        email,
                                        r.plan.clone(),
                                        now_secs,
                                    )
                            {
                                codex_displays
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push(display);
                            }
                            let identity = if collect_identity
                                && unique_profile
                                && profile.is_some_and(|p| p.is_absolute() && p.is_dir())
                            {
                                crate::trail::codex_identity(&r)
                            } else {
                                None
                            };
                            if r.verified_chatgpt
                                && r.ordinary_usage_allowed
                                && !r.rate_limit_reached
                                && stale_codex_session_limit(
                                    &account.readiness,
                                    account.usage.as_ref(),
                                    &r.usage,
                                    now_secs,
                                )
                            {
                                account.readiness = vapor_proto::AccountReadiness::Ready;
                                readiness_changed = true;
                            } else if matches!(
                                &account.readiness,
                                vapor_proto::AccountReadiness::Limited {
                                    resets_at_secs: Some(until),
                                    reason,
                                } if reason == vapor_core::ranking::LIMIT_SEEN && *until > now_secs
                            ) {
                                preserve_unreplaced_limit_windows(
                                    account.usage.as_ref(),
                                    &mut r.usage,
                                    now_secs,
                                );
                            }
                            Some((r.usage, identity))
                        }
                        Err(err) => {
                            probe_error = Some(err);
                            None
                        }
                    }
                }
                ProviderKind::Antigravity => match probe_antigravity_usage(&bin, now_secs).await {
                    Ok(v) => Some(v),
                    Err(err) => {
                        probe_error = Some(err);
                        None
                    }
                },
            };
            // A cached meter is never evidence for spending a reset credit.
            let native = observed.is_some();
            outcomes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(ProbeOutcome {
                    account_id: account.id.clone(),
                    observed_at_secs: now_secs,
                    error: if native { None } else { probe_error },
                });
            let result = observed.or_else(|| {
                let cached = extract_capacity_usage(
                    fallback.as_ref().as_ref()?,
                    &account,
                    (!local_claude).then_some(now_secs),
                )?;
                // A local cache has no payer proof. It cannot refill a cleared slot or
                // replace a meter with one that predates the new login's first reading.
                (!local_claude
                    || account.usage.as_ref().is_some_and(|last| {
                        cached.observed_at_secs > last.observed_at_secs
                            && cached.observed_at_secs <= now_secs
                    }))
                .then_some((cached, None))
            });
            let Some((mut usage, identity)) = result else {
                account.usage = None;
                return readiness_changed.then_some((idx, account, None, false));
            };
            if account.provider == ProviderKind::Claude {
                usage.earned_reset_available = verify_claude_reset_offer(
                    &account,
                    &usage,
                    now_secs,
                    &bin,
                    reset_payer.as_ref(),
                )
                .await;
            }
            account.usage = Some(usage);
            Some((idx, account, identity, native))
        });
    }
    let mut observations = Vec::new();
    while let Some(job) = jobs.join_next().await {
        if let Ok(Some(item)) = job {
            observations.push(item);
        }
    }
    observations.sort_by_key(|(idx, ..)| *idx);
    let logins = std::mem::take(&mut *logins.lock().unwrap_or_else(|e| e.into_inner()));
    let codex_displays =
        std::mem::take(&mut *codex_displays.lock().unwrap_or_else(|e| e.into_inner()));
    let outcomes = std::mem::take(&mut *outcomes.lock().unwrap_or_else(|e| e.into_inner()));
    ProbePass {
        updated: observations
            .into_iter()
            .map(|(_, a, i, n)| (a, i, n))
            .collect(),
        logins,
        codex_displays,
        outcomes,
    }
}

pub(crate) fn resolve_agy_bin() -> String {
    for key in ["VAPOR_AGY_BIN", "OH_AGY_BIN"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "agy".to_string()
}

pub(crate) use vapor_providers::claude_auth::bin as resolve_claude_bin;

pub(crate) fn resolve_codex_bin() -> String {
    if let Ok(val) = std::env::var("VAPOR_CODEX_BIN") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "codex".to_string()
}

fn all_usage_windows(usage: &UsageSnapshot) -> impl Iterator<Item = &QuotaWindow> {
    usage.five_hour.iter().chain(&usage.weekly).chain(
        usage
            .groups
            .iter()
            .flat_map(|group| group.five_hour.iter().chain(&group.weekly)),
    )
}

/// A session can limit the entire account without identifying the meter.
/// Release it early only after seeing the capped meter's replacement, or when
/// Codex reports a brand-new zero-usage cycle past an earlier long cooldown.
/// A different meter can roll over while the original limit is in force.
fn stale_codex_session_limit(
    readiness: &vapor_proto::AccountReadiness,
    previous_usage: Option<&UsageSnapshot>,
    fresh_usage: &UsageSnapshot,
    now_secs: u64,
) -> bool {
    const RESET_JITTER_SECS: u64 = 60;
    const FALLBACK_COOLDOWN_SECS: u64 = 3_600;
    let vapor_proto::AccountReadiness::Limited {
        resets_at_secs: Some(limit_until),
        reason,
    } = readiness
    else {
        return false;
    };
    if reason != vapor_core::ranking::LIMIT_SEEN || *limit_until <= now_secs {
        return false;
    }
    let mut has_fresh_window = false;
    let mut all_fresh_zero_past_limit = true;
    for w in all_usage_windows(fresh_usage) {
        has_fresh_window = true;
        if w.used >= BasisPoints::FULL
            || !w
                .resets_at_secs
                .is_some_and(|at| at > now_secs && at.abs_diff(*limit_until) > RESET_JITTER_SECS)
        {
            return false;
        }
        if w.used != BasisPoints::ZERO
            || !w
                .resets_at_secs
                .is_some_and(|at| at > limit_until.saturating_add(RESET_JITTER_SECS))
        {
            all_fresh_zero_past_limit = false;
        }
    }
    if !has_fresh_window {
        return false;
    }

    // An ordinary meter cannot lift a separate model limit, and a partial reading that
    // drops an unexpired primary/weekly window or capped group cannot lift an active cap.
    let capped = |w: &QuotaWindow| {
        w.used >= BasisPoints::FULL && w.resets_at_secs.is_none_or(|at| at > now_secs)
    };
    if let Some(previous) = previous_usage
        && previous
            .groups
            .iter()
            .any(|g| g.five_hour.iter().chain(&g.weekly).any(capped))
    {
        return false;
    }
    let has_capped_previous = previous_usage.is_some_and(|prev| {
        prev.five_hour.iter().chain(&prev.weekly).any(capped)
            || prev
                .groups
                .iter()
                .any(|g| g.five_hour.iter().chain(&g.weekly).any(capped))
    });
    let preserved_windows = previous_usage.is_none_or(|prev| {
        (prev.five_hour.is_none() || fresh_usage.five_hour.is_some())
            && (prev.weekly.is_none() || fresh_usage.weekly.is_some())
    });
    // When Codex confirms a brand-new 0%-used cycle resetting strictly after a long
    // cooldown (>1h fallback) and no previous meter was capped or dropped, lift the stale
    // limit even if the prior reading was <100%, already updated to 0%, or absent.
    if all_fresh_zero_past_limit
        && !has_capped_previous
        && preserved_windows
        && *limit_until > now_secs.saturating_add(FALLBACK_COOLDOWN_SECS)
    {
        return true;
    }
    let Some(previous) = previous_usage else {
        return false;
    };
    let mut matched = false;
    for (old, new) in [
        (&previous.five_hour, &fresh_usage.five_hour),
        (&previous.weekly, &fresh_usage.weekly),
    ] {
        if let Some(old) = old.as_ref().filter(|old| capped(old)) {
            let Some(before) = old.resets_at_secs else {
                return false;
            };
            let Some(after) = new else { return false };
            if after.window_secs != old.window_secs
                || after
                    .resets_at_secs
                    .is_none_or(|at| at.abs_diff(before) <= RESET_JITTER_SECS)
            {
                return false;
            }
            matched |= before.abs_diff(*limit_until) <= RESET_JITTER_SECS;
        }
    }
    matched
}

/// While a `LIMIT_SEEN` cooldown stays active, carry forward any still-unexpired
/// primary/weekly window or capped model group that a partial probe omitted so a
/// subsequent probe cannot bypass the missing-window or model-group guards.
fn preserve_unreplaced_limit_windows(
    previous_usage: Option<&UsageSnapshot>,
    fresh_usage: &mut UsageSnapshot,
    now_secs: u64,
) {
    let Some(previous) = previous_usage else {
        return;
    };
    let unexpired = |w: &QuotaWindow| w.resets_at_secs.is_none_or(|at| at > now_secs);
    let capped = |w: &QuotaWindow| w.used >= BasisPoints::FULL && unexpired(w);
    if fresh_usage.five_hour.is_none()
        && let Some(prev_five) = previous.five_hour.as_ref().filter(|w| unexpired(w))
    {
        fresh_usage.five_hour = Some(prev_five.clone());
    }
    if fresh_usage.weekly.is_none()
        && let Some(prev_week) = previous.weekly.as_ref().filter(|w| unexpired(w))
    {
        fresh_usage.weekly = Some(prev_week.clone());
    }
    for group in &previous.groups {
        let group_capped = group.five_hour.iter().chain(&group.weekly).any(capped);
        if group_capped && !fresh_usage.groups.iter().any(|g| g.name == group.name) {
            fresh_usage.groups.push(group.clone());
        }
    }
}

async fn probe_claude_usage_native(
    claude_bin: &str,
    config_dir: Option<&str>,
    now_secs: u64,
) -> Result<UsageSnapshot, String> {
    let bin = claude_bin.to_string();
    let cfg = config_dir.map(PathBuf::from);
    crate::blocking::run(move || {
        probe_claude_usage_sync(&bin, cfg.as_deref(), now_secs, NATIVE_PROBE_TIMEOUT)
    })
    .await
    .map_err(|_| "claude usage probe task aborted".to_string())?
    .map(|report| report.snapshot)
}

/// Each request owns one slot. Invalidation or replacement prevents a late result
/// from reintroducing an old credit after a new browser login or payer switch.
fn reset_slot(id: &str, key: &str, reset: Option<u64>, now: u64) -> Option<Arc<ClaudeResetSlot>> {
    let mut cache = claude_reset_cache().lock().ok()?;
    if let Some(slot) = cache.get(id)
        && slot.payer_key == key
        && slot.resets_at_secs == reset
        && slot.reading.get().is_some_and(|r| {
            now.checked_sub(r.checked_at_secs)
                .is_some_and(|age| age < r.ttl_secs)
        })
    {
        return Some(Arc::clone(slot));
    }
    let slot = Arc::new(ClaudeResetSlot {
        payer_key: key.to_owned(),
        resets_at_secs: reset,
        reading: OnceLock::new(),
    });
    cache.insert(id.to_owned(), Arc::clone(&slot));
    Some(slot)
}

fn finish_reset_check(
    id: &str,
    slot: &Arc<ClaudeResetSlot>,
    reading: CachedClaudeResetCheck,
) -> bool {
    let Ok(cache) = claude_reset_cache().lock() else {
        return false;
    };
    let current = cache
        .get(id)
        .is_some_and(|active| Arc::ptr_eq(active, slot));
    let offered = reading.offer_ready;
    current && slot.reading.set(reading).is_ok() && offered
}

async fn verify_claude_reset_offer(
    account: &AccountRecord,
    snapshot: &UsageSnapshot,
    now_secs: u64,
    bin: &str,
    payer: Option<&ClaudeResetPayer>,
) -> bool {
    let Some((payer, path)) = payer
        .zip(account.config_dir.as_deref().map(Path::new))
        .filter(|_| is_weekly_reset_candidate(snapshot, now_secs))
    else {
        invalidate_claude_reset_cache(&account.id.0);
        return false;
    };
    let reset = snapshot.weekly.as_ref().and_then(|w| w.resets_at_secs);
    let Some(slot) = reset_slot(&account.id.0, &payer.key, reset, now_secs) else {
        return false;
    };
    if let Some(reading) = slot.reading.get() {
        return reading.offer_ready;
    }
    let browser_url = resolve_browser_url();
    let browser_token = resolve_browser_token();
    let profile = account.id.0.clone();
    let expected_email = payer.email.clone();

    let outcome = crate::blocking::run(move || {
        check_claude_reset_via_browser(
            &browser_url,
            browser_token.as_deref(),
            &profile,
            Some(&expected_email),
            CLAUDE_BROWSER_CHECK_TIMEOUT,
        )
    })
    .await
    .unwrap_or_else(|_| ClaudeResetCheckOutcome::Unavailable {
        reason: "claude reset verification task panicked".to_string(),
    });

    let (offer_ready, ttl_secs) = match outcome {
        ClaudeResetCheckOutcome::OfferReady { .. } => (true, CLAUDE_RESET_CACHE_TTL_OFFER_SECS),
        ClaudeResetCheckOutcome::NotOffered { .. }
        | ClaudeResetCheckOutcome::NeedsSignIn { .. } => {
            (false, CLAUDE_RESET_CACHE_TTL_NEGATIVE_SECS)
        }
        ClaudeResetCheckOutcome::NotConnected => (false, CLAUDE_RESET_CACHE_TTL_NOT_CONNECTED_SECS),
        ClaudeResetCheckOutcome::Unavailable { .. } => {
            return false;
        }
    };

    // The browser check may have taken several seconds. Recheck the native payer
    // before returning the result or retaining it for subsequent probes.
    let current = crate::trail::claude_status(bin, path)
        .await
        .as_ref()
        .and_then(|v| claude_reset_payer(v, path));
    if current.as_ref() != Some(payer) {
        return false;
    }
    finish_reset_check(
        &account.id.0,
        &slot,
        CachedClaudeResetCheck {
            offer_ready,
            checked_at_secs: now_secs,
            ttl_secs,
        },
    )
}

async fn probe_codex_usage_native(
    codex_bin: &str,
    config_dir: Option<&str>,
    now_secs: u64,
) -> Result<vapor_providers::codex_rpc::CodexRateLimitsReading, String> {
    let bin = codex_bin.to_string();
    let cfg = config_dir.map(PathBuf::from);
    crate::blocking::run(move || {
        probe_codex_usage_sync(&bin, cfg.as_deref(), now_secs, NATIVE_PROBE_TIMEOUT)
    })
    .await
    .map_err(|_| "codex usage probe task aborted".to_string())?
}

async fn probe_antigravity_usage(
    agy_bin: &str,
    now_secs: u64,
) -> Result<(UsageSnapshot, Option<Identity>), String> {
    let mut cmd = Command::new(agy_bin);
    cmd.args(["usage", "--json"])
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(AGY_PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("agy usage timed out after {}s", AGY_PROBE_TIMEOUT.as_secs()))?
        .map_err(|err| format!("failed to launch agy usage: {err}"))?;
    if !output.status.success() {
        return Err(format!("agy usage exited with status {}", output.status));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let usage = parse_agy_usage_json(stdout.trim(), now_secs)?;
    Ok((usage, crate::trail::agy_identity(&stdout)))
}

fn load_vapor_usage_json(home_dir: &Path) -> Option<Value> {
    let path = home_dir.join(".config").join("vapor").join("usage.json");
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn extract_capacity_usage(
    root: &Value,
    account: &AccountRecord,
    undated_fallback: Option<u64>,
) -> Option<UsageSnapshot> {
    let provider_key = account.provider.as_str();
    let observed_at = root
        .get("checkedAt")
        .or_else(|| root.get("checked_at"))
        .or_else(|| root.get("observed_at_secs"))
        .and_then(parse_timestamp_secs)
        .or(undated_fallback)?;

    let mut entries: Vec<(Option<&str>, &Value)> = Vec::new();

    if let Some(provider_obj) = root
        .get("providers")
        .and_then(|p| p.get(provider_key))
        .or_else(|| root.get(provider_key))
        && let Some(accts) = provider_obj.get("accounts")
    {
        collect_account_entries(accts, &mut entries);
    }

    if let Some(accts) = root.get("accounts") {
        collect_account_entries(accts, &mut entries);
    }

    let matched = entries
        .into_iter()
        .find(|(key_hint, entry)| entry_matches_account(*key_hint, entry, account))?;

    parse_capacity_entry_usage(matched.1, observed_at)
}

fn collect_account_entries<'a>(val: &'a Value, out: &mut Vec<(Option<&'a str>, &'a Value)>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                if item.is_object() {
                    out.push((None, item));
                }
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if v.is_object() {
                    out.push((Some(k.as_str()), v));
                }
            }
        }
        _ => {}
    }
}

fn entry_matches_account(key_hint: Option<&str>, entry: &Value, account: &AccountRecord) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };

    if let Some(prov) = obj.get("provider").and_then(Value::as_str)
        && !prov.eq_ignore_ascii_case(account.provider.as_str())
    {
        return false;
    }

    let id_full = account.id.0.as_str();
    let id_stripped = id_full
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(id_full);
    let label = account.label.as_str();

    let dir_hash = account.config_dir.as_deref().and_then(|dir| {
        let p = Path::new(dir);
        let name = p.file_name().and_then(|n| n.to_str());
        match name {
            Some("config" | "home") => p
                .parent()
                .and_then(|par| par.file_name())
                .and_then(|n| n.to_str()),
            other => other,
        }
    });

    let mut account_keys: Vec<&str> = vec![id_full, id_stripped, label];
    if let Some(hash) = dir_hash {
        account_keys.push(hash);
    }

    let mut entry_keys: Vec<&str> = Vec::new();
    if let Some(k) = key_hint {
        entry_keys.push(k);
    }
    for field in [
        "id",
        "accountId",
        "account_id",
        "label",
        "name",
        "email",
        "profileKey",
        "profile_key",
    ] {
        if let Some(s) = obj.get(field).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                entry_keys.push(trimmed);
            }
        }
    }

    for ak in &account_keys {
        for ek in &entry_keys {
            if ak.eq_ignore_ascii_case(ek) {
                return true;
            }
        }
    }

    false
}

fn parse_capacity_entry_usage(entry: &Value, observed_at_secs: u64) -> Option<UsageSnapshot> {
    let obj = entry.as_object()?;

    let mut five_hour = [
        "five_hour",
        "fiveHour",
        "5h",
        "window5h",
        "shortWindow",
        "short_window",
    ]
    .into_iter()
    .find_map(|k| obj.get(k))
    .and_then(|v| parse_window_object(v, FIVE_HOUR_WINDOW_SECS));

    let mut weekly = [
        "weekly",
        "seven_day",
        "sevenDay",
        "7d",
        "window7d",
        "longWindow",
        "long_window",
    ]
    .into_iter()
    .find_map(|k| obj.get(k))
    .and_then(|v| parse_window_object(v, WEEKLY_WINDOW_SECS));

    if five_hour.is_none()
        && let Some(used) = [
            "fiveHourUsedPercent",
            "five_hour_used_percent",
            "five_hour_percent",
            "usedPercent5h",
            "used_percent_5h",
            "pct5h",
        ]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_percent_to_bps)
    {
        let resets_at_secs = [
            "fiveHourResetAt",
            "five_hour_reset_at",
            "fiveHourResetsAt",
            "resetAt5h",
            "resets_at_5h",
        ]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_timestamp_secs);
        five_hour = Some(QuotaWindow {
            used,
            resets_at_secs,
            window_secs: FIVE_HOUR_WINDOW_SECS,
        });
    }

    if weekly.is_none()
        && let Some(used) = [
            "weeklyUsedPercent",
            "weekly_used_percent",
            "weekly_percent",
            "sevenDayUsedPercent",
            "seven_day_used_percent",
            "usedPercent7d",
            "used_percent_7d",
            "pct7d",
        ]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_percent_to_bps)
    {
        let resets_at_secs = [
            "weeklyResetAt",
            "weekly_reset_at",
            "sevenDayResetAt",
            "seven_day_reset_at",
            "resetAt7d",
            "resets_at_7d",
        ]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_timestamp_secs);
        weekly = Some(QuotaWindow {
            used,
            resets_at_secs,
            window_secs: WEEKLY_WINDOW_SECS,
        });
    }

    // Fallback: single-window shape (e.g., account with usedPercent + resetAt + windowSeconds).
    if five_hour.is_none()
        && weekly.is_none()
        && let Some(used) = ["usedPercent", "used_percent", "utilization", "percent"]
            .into_iter()
            .find_map(|k| obj.get(k))
            .and_then(parse_percent_to_bps)
    {
        let resets_at_secs = [
            "resetAt",
            "resetsAt",
            "reset_at",
            "resets_at",
            "resets_at_secs",
        ]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_timestamp_secs);
        let window_secs = ["windowSeconds", "window_secs", "windowSecs"]
            .into_iter()
            .find_map(|k| obj.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(FIVE_HOUR_WINDOW_SECS);
        let win = QuotaWindow {
            used,
            resets_at_secs,
            window_secs,
        };
        if window_secs >= 86_400 {
            weekly = Some(win);
        } else {
            five_hour = Some(win);
        }
    }

    if five_hour.is_none() && weekly.is_none() {
        return None;
    }

    let earned_reset_available = obj
        .get("earned_reset_available")
        .or_else(|| obj.get("earnedResetAvailable"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(UsageSnapshot {
        observed_at_secs,
        five_hour,
        weekly,
        groups: Vec::new(),
        earned_reset_available,
    })
}

fn parse_window_object(val: &Value, default_window_secs: u64) -> Option<QuotaWindow> {
    let obj = val.as_object()?;
    let used = if let Some(bps) = obj.get("used_bps").and_then(Value::as_u64) {
        BasisPoints(bps.min(10_000) as u16)
    } else if let Some(pct) = ["usedPercent", "used_percent", "percent", "utilization"]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(parse_percent_to_bps)
    {
        pct
    } else if let Some(rem_pct) = ["remainingPercent", "remaining_percent"]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        percent_to_bps(100.0 - rem_pct.clamp(0.0, 100.0))
    } else if let Some(frac) = obj
        .get("used_fraction")
        .or_else(|| obj.get("usedFraction"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        percent_to_bps(frac.clamp(0.0, 1.0) * 100.0)
    } else {
        let rem = obj
            .get("remaining_fraction")
            .or_else(|| obj.get("remainingFraction"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())?;
        percent_to_bps((1.0 - rem.clamp(0.0, 1.0)) * 100.0)
    };

    let resets_at_secs = [
        "resetAt",
        "resetsAt",
        "reset_at",
        "resets_at",
        "resets_at_secs",
        "reset_time",
        "resetTime",
    ]
    .into_iter()
    .find_map(|k| obj.get(k))
    .and_then(parse_timestamp_secs);

    let window_secs = ["windowSeconds", "window_secs", "windowSecs"]
        .into_iter()
        .find_map(|k| obj.get(k))
        .and_then(Value::as_u64)
        .unwrap_or(default_window_secs);

    Some(QuotaWindow {
        used,
        resets_at_secs,
        window_secs,
    })
}

fn parse_percent_to_bps(val: &Value) -> Option<BasisPoints> {
    let n = val.as_f64()?;
    if !n.is_finite() {
        return None;
    }
    Some(percent_to_bps(n))
}

fn percent_to_bps(pct: f64) -> BasisPoints {
    let clamped = pct.clamp(0.0, 100.0);
    let bps = (clamped * 100.0).round() as u16;
    BasisPoints(bps.min(10_000))
}

fn parse_timestamp_secs(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return Some(if n > 10_000_000_000 { n / 1_000 } else { n });
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(n) = trimmed.parse::<u64>() {
            return Some(if n > 10_000_000_000 { n / 1_000 } else { n });
        }
        return parse_rfc3339_to_unix_secs(trimmed);
    }
    None
}

fn parse_rfc3339_to_unix_secs(input: &str) -> Option<u64> {
    let bytes = input.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year: i64 = input[0..4].parse().ok()?;
    let month: u32 = input[5..7].parse().ok()?;
    let day: u32 = input[8..10].parse().ok()?;
    let hour: u32 = input[11..13].parse().ok()?;
    let minute: u32 = input[14..16].parse().ok()?;
    let second: u32 = input[17..19].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut idx = 19;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
    }

    let tz = &input[idx..];
    let offset_secs: i64 = if tz.eq_ignore_ascii_case("Z") {
        0
    } else if tz.len() == 6
        && (tz.starts_with('+') || tz.starts_with('-'))
        && tz.as_bytes()[3] == b':'
    {
        let sign = if tz.starts_with('+') { 1i64 } else { -1i64 };
        let tz_h: i64 = tz[1..3].parse().ok()?;
        let tz_m: i64 = tz[4..6].parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m_adj = (month as i64) + if month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second as i64))?
        .checked_sub(offset_secs)?;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use vapor_proto::{AccountId, AccountReadiness, HostId};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-probe-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn sample_account(id: &str, label: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: label.to_string(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: provider != ProviderKind::Antigravity,
        }
    }

    // Pin the test fixture's CODEX_HOME to the temporary home directory.
    fn codex_account(home: &Path, name: &str) -> AccountRecord {
        AccountRecord {
            config_dir: Some(home.join(".codex").to_string_lossy().into_owned()),
            ..sample_account(&format!("codex:{name}"), name, ProviderKind::Codex)
        }
    }

    #[tokio::test]
    async fn cached_reset_offer_requires_current_native_payer() {
        let account = sample_account("claude:reset-payer-test", "Old label", ProviderKind::Claude);
        let snapshot = UsageSnapshot {
            observed_at_secs: 100,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(10_000),
                resets_at_secs: Some(100_000),
                window_secs: WEEKLY_WINDOW_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        };
        let first = serde_json::json!({"loggedIn":true,"authMethod":"claude.ai","orgId":"org-a","accountId":"seat","email":"A@example.org"});
        let mut second = first.clone();
        second["orgId"] = "org-b".into();
        let a = claude_reset_payer(&first, Path::new("/profile")).unwrap();
        let b = claude_reset_payer(&second, Path::new("/profile")).unwrap();
        assert_ne!(a.key, b.key);
        assert_eq!(a.email, "a@example.org");
        let mut unknown = first.clone();
        unknown["email"] = Value::Null;
        assert!(claude_reset_payer(&unknown, Path::new("/profile")).is_none());

        let id = &account.id.0;
        let slot_a = reset_slot(id, &a.key, Some(100_000), 100).unwrap();
        let credit = || CachedClaudeResetCheck {
            offer_ready: true,
            checked_at_secs: 100,
            ttl_secs: 300,
        };
        assert!(finish_reset_check(id, &slot_a, credit()));
        assert!(
            reset_slot(id, &a.key, Some(100_000), 101)
                .unwrap()
                .reading
                .get()
                .unwrap()
                .offer_ready
        );
        let slot_b = reset_slot(id, &b.key, Some(100_000), 101).unwrap();
        assert!(slot_b.reading.get().is_none());
        assert!(!finish_reset_check(id, &slot_a, credit()));
        assert!(!verify_claude_reset_offer(&account, &snapshot, 101, "/no-provider", None).await);
        assert!(!finish_reset_check(id, &slot_b, credit()));

        let in_flight = reset_slot(id, &a.key, Some(100_000), 102).unwrap();
        let current = reset_slot(id, &b.key, Some(100_000), 102).unwrap();
        assert!(!finish_reset_check(id, &in_flight, credit()));
        assert!(current.reading.get().is_none());
        assert!(finish_reset_check(id, &current, credit()));
        invalidate_claude_reset_cache(id);
    }

    #[tokio::test]
    async fn probes_claude_and_codex_from_vapor_usage_json() {
        let home = unique_temp_dir("capacity");
        let vapor_cfg = home.join(".config/vapor");
        fs::create_dir_all(&vapor_cfg).unwrap();
        fs::write(
            vapor_cfg.join("usage.json"),
            r#"{
                "checkedAt": 1700000000000,
                "providers": {
                    "claude": {
                        "accounts": [
                            {
                                "id": "hraness",
                                "five_hour": { "usedPercent": 32.5, "resetAt": 1700003600 },
                                "weekly": { "usedPercent": 64.0, "resetAt": "2026-12-10T00:00:00Z" }
                            }
                        ]
                    },
                    "codex": {
                        "accounts": [
                            {
                                "id": "team-codex",
                                "label": "team-codex",
                                "usedPercent": 45.0,
                                "resetAt": 1700010000,
                                "windowSeconds": 18000
                            }
                        ]
                    }
                }
            }"#,
        )
        .unwrap();

        let accounts = vec![
            sample_account("claude:hraness", "hraness", ProviderKind::Claude),
            codex_account(&home, "team-codex"),
            codex_account(&home, "unknown"),
        ];

        let updated = probe_local_usage_with_bins(
            &accounts,
            &home,
            1_700_000_050,
            "nonexistent-agy",
            "nonexistent-claude",
            "nonexistent-codex",
        )
        .await;
        assert_eq!(updated.len(), 2);

        let claude = updated
            .iter()
            .find(|a| a.id == AccountId("claude:hraness".to_string()))
            .expect("updated claude");
        let claude_usage = claude.usage.as_ref().expect("claude usage");
        assert_eq!(claude_usage.observed_at_secs, 1_700_000_000);
        assert_eq!(
            claude_usage.five_hour.as_ref().unwrap().used,
            BasisPoints(3_250)
        );
        assert_eq!(
            claude_usage.five_hour.as_ref().unwrap().resets_at_secs,
            Some(1_700_003_600)
        );
        assert_eq!(
            claude_usage.weekly.as_ref().unwrap().used,
            BasisPoints(6_400)
        );
        assert!(
            claude_usage
                .weekly
                .as_ref()
                .unwrap()
                .resets_at_secs
                .is_some()
        );

        let codex = updated
            .iter()
            .find(|a| a.id == AccountId("codex:team-codex".to_string()))
            .expect("updated codex");
        let codex_usage = codex.usage.as_ref().expect("codex usage");
        assert_eq!(
            codex_usage.five_hour.as_ref().unwrap().used,
            BasisPoints(4_500)
        );
        assert_eq!(
            codex_usage.five_hour.as_ref().unwrap().resets_at_secs,
            Some(1_700_010_000)
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn missing_or_invalid_capacity_json_is_non_fatal() {
        let home = unique_temp_dir("missing-capacity");
        let accounts = vec![sample_account("claude:a", "a", ProviderKind::Claude)];
        let updated = probe_local_usage_with_bins(
            &accounts,
            &home,
            100,
            "nonexistent-agy",
            "nonexistent-claude",
            "nonexistent-codex",
        )
        .await;
        assert!(updated.is_empty());

        let vapor_cfg = home.join(".config/vapor");
        fs::create_dir_all(&vapor_cfg).unwrap();
        fs::write(vapor_cfg.join("usage.json"), "not json").unwrap();
        let updated = probe_local_usage_with_bins(
            &accounts,
            &home,
            100,
            "nonexistent-agy",
            "nonexistent-claude",
            "nonexistent-codex",
        )
        .await;
        assert!(updated.is_empty());

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts a mock agy script (scripts/long-tests.sh)"]
    async fn a_global_agy_meter_cannot_be_copied_to_multiple_accounts() {
        let home = unique_temp_dir("ambiguous-agy");
        let script = home.join("agy");
        vapor_test_support::write_executable(
            &script,
            "#!/bin/sh\necho '{\"buckets\":[{\"id\":\"gemini-weekly\",\"remaining_fraction\":0.5}]}'",
            0o755,
        );
        let accounts = [
            sample_account("antigravity:local", "local", ProviderKind::Antigravity),
            sample_account("antigravity:other", "other", ProviderKind::Antigravity),
        ];
        assert!(
            probe_local_usage_with_bins(
                &accounts,
                &home,
                7,
                script.to_str().unwrap(),
                "missing",
                "missing"
            )
            .await
            .is_empty()
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts a mock agy script (scripts/long-tests.sh)"]
    async fn probes_antigravity_via_agy_usage_json() {
        let home = unique_temp_dir("agy-probe");
        let script = home.join("fake-agy");
        vapor_test_support::write_executable(
            &script,
            r#"#!/bin/sh
if [ "$1" = "usage" ] && [ "$2" = "--json" ] && [ "$AGY_CLI_DISABLE_AUTO_UPDATE" = "true" ]; then
  printf '{"buckets":[{"id":"gemini-5h","remaining_fraction":0.75,"reset_time":1700005000},{"id":"gemini-weekly","remaining_fraction":0.5,"reset_time":1700500000}]}'
  exit 0
fi
exit 1
"#,
            0o755,
        );

        let mut agy = sample_account(
            "antigravity:local",
            "Antigravity (local)",
            ProviderKind::Antigravity,
        );
        agy.pinned_host = Some(HostId("local".to_string()));

        let updated = probe_local_usage_with_bins(
            &[agy],
            &home,
            1_700_000_123,
            script.to_str().unwrap(),
            "nonexistent-claude",
            "nonexistent-codex",
        )
        .await;
        assert_eq!(updated.len(), 1);
        let usage = updated[0].usage.as_ref().expect("agy usage");
        assert_eq!(usage.observed_at_secs, 1_700_000_123);
        assert_eq!(usage.five_hour.as_ref().unwrap().used, BasisPoints(2_500));
        assert_eq!(usage.weekly.as_ref().unwrap().used, BasisPoints(5_000));

        let _ = fs::remove_dir_all(&home);
    }

    /// Waits for a fixture process to create `path`. It polls on a timer rather than
    /// spinning: a spin held a CPU the fixture needed on a four-CPU runner.
    #[cfg(unix)]
    async fn until_exists(path: &Path) {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
    async fn refresh_respects_native_claude_signout_and_profile_scope() {
        use crate::state::DaemonState;
        use std::env;
        use vapor_proto::{AccountReadiness, HostId};

        const NAME: &str = "probe::tests::refresh_respects_native_claude_signout_and_profile_scope";
        if env::var_os("VAPOR_CLAUDE_PROBE_FIXTURE").is_none() {
            let home = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(env::current_exe().unwrap())
                // This test is ignored, so the child names ignored tests too; the
                // count below proves the fixture ran rather than being filtered out.
                .args(["--exact", NAME, "--include-ignored", "--nocapture"])
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", "/usr/bin:/bin")
                .env("VAPOR_CLAUDE_PROBE_FIXTURE", "1")
                .env("VAPOR_CLAUDE_BIN", home.path().join("claude"))
                .stderr(std::process::Stdio::inherit())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success(), "{stdout}");
            assert!(stdout.contains("test result: ok. 1 passed;"), "{stdout}");
            return;
        }
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        let profile = home.join(".claude");
        fs::create_dir_all(&profile).unwrap();
        let bin = home.join("claude");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
if [ "$*" = 'auth status --json' ]; then
    if [ -p "$CLAUDE_CONFIG_DIR/release" ]; then : > "$CLAUDE_CONFIG_DIR/entered"; read -r _ < "$CLAUDE_CONFIG_DIR/release"; fi
    cat "$CLAUDE_CONFIG_DIR/status"
elif [ -f "$CLAUDE_CONFIG_DIR/next" ]; then
    cp "$CLAUDE_CONFIG_DIR/next" "$CLAUDE_CONFIG_DIR/status"
    echo '{"type":"result","num_turns":0,"total_cost_usd":0,"result":"Current session: 25% used · resets 3pm (UTC)"}'
else
    exit 2
fi
"#,
            0o700,
        );
        let state = DaemonState::new(Default::default(), Some(home.join("pool.json")), None);
        let mut native = sample_account("claude:default", "Personal", ProviderKind::Claude);
        native.config_dir = Some(profile.to_str().unwrap().into());
        let mut elsewhere = sample_account("claude:elsewhere", "Remote", ProviderKind::Claude);
        elsewhere.config_dir = native.config_dir.clone();
        elsewhere.host_id = Some(HostId("fixture-remote".into()));
        let mut custom = sample_account("claude:manual", "Manual", ProviderKind::Claude);
        custom.config_dir = Some(home.join("custom").to_string_lossy().into_owned());
        fs::create_dir_all(custom.config_dir.as_ref().unwrap()).unwrap();
        fs::write(home.join("custom/status"), r#"{"loggedIn":false}"#).unwrap();
        for row in [&native, &elsewhere, &custom] {
            state.upsert_account(row.clone()).await.unwrap();
        }
        for (body, expected) in [
            (r#"{"loggedIn":false}"#, AccountReadiness::SignedOut),
            ("not a status", AccountReadiness::SignedOut),
            (r#"{"loggedIn":true}"#, AccountReadiness::Ready),
        ] {
            fs::write(profile.join("status"), body).unwrap();
            let snap = state
                .probe_local_usage_with_home_and_bins(
                    &home,
                    "missing-agy",
                    bin.to_str().unwrap(),
                    "missing-codex",
                )
                .await
                .unwrap();
            for row in [&native, &elsewhere, &custom] {
                let actual = snap.accounts.iter().find(|a| a.id == row.id).unwrap();
                assert_eq!(
                    actual.readiness,
                    if row.id == native.id {
                        expected.clone()
                    } else {
                        AccountReadiness::Ready
                    }
                );
                assert_eq!(actual.label, row.label);
            }
        }
        let held = AccountReadiness::Held {
            reason: "maintenance".into(),
        };
        for (body, expected) in [
            (r#"{"loggedIn":false}"#, AccountReadiness::SignedOut),
            ("broken", vapor_providers::claude_auth::unverified()),
            (r#"{"loggedIn":true}"#, AccountReadiness::Ready),
        ] {
            fs::write(profile.join("status"), body).unwrap();
            state
                .hold_account(&native.id, "maintenance".into())
                .await
                .unwrap();
            assert_eq!(
                state
                    .unhold_account(&native.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .readiness,
                expected
            );
        }

        let original =
            r#"{"loggedIn":true,"authMethod":"claude.ai","orgId":"fixture","accountId":"one"}"#;
        let replacement =
            r#"{"loggedIn":true,"authMethod":"claude.ai","orgId":"fixture","accountId":"two"}"#;
        for (prior, later, expected) in [
            (
                AccountReadiness::Ready,
                r#"{"loggedIn":false}"#,
                AccountReadiness::SignedOut,
            ),
            (
                AccountReadiness::SignedOut,
                replacement,
                AccountReadiness::Ready,
            ),
            (held.clone(), r#"{"loggedIn":false}"#, held.clone()),
        ] {
            let mut enrolled = native.clone();
            enrolled.readiness = prior;
            enrolled.usage = Some(UsageSnapshot {
                observed_at_secs: 1,
                five_hour: None,
                weekly: None,
                groups: Vec::new(),
                earned_reset_available: true,
            });
            state.upsert_account(enrolled).await.unwrap();
            fs::write(profile.join("status"), original).unwrap();
            fs::write(profile.join("next"), later).unwrap();
            let mut events = state.subscribe();
            let snap = state
                .probe_local_usage_with_home_and_bins(
                    &home,
                    "missing",
                    bin.to_str().unwrap(),
                    "missing",
                )
                .await
                .unwrap();
            let row = snap.accounts.iter().find(|r| r.id == native.id).unwrap();
            assert_eq!(row.readiness, expected);
            assert!(
                row.usage.is_none(),
                "the previous payer's meter/offer cannot survive sign-out or a payer change"
            );
            while let Ok(event) = events.try_recv() {
                assert!(
                    !matches!(event, vapor_proto::PoolEvent::UsageObserved {account_id,..} if account_id == native.id)
                );
            }
        }
        fs::remove_file(profile.join("next")).unwrap();
        let cache = home.join(".config/vapor");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("usage.json"), r#"{"providers":{"claude":{"accounts":[{"id":"default","usedPercent":91,"resetAt":1700010000}]}}}"#).unwrap();
        fs::write(profile.join("status"), original).unwrap();
        state
            .hold_account(&native.id, "maintenance".into())
            .await
            .unwrap();
        state.unhold_account(&native.id).await.unwrap();
        let snap = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing",
                bin.to_str().unwrap(),
                "missing",
            )
            .await
            .unwrap();
        assert!(
            snap.accounts
                .iter()
                .find(|a| a.id == native.id)
                .unwrap()
                .usage
                .is_none()
        );
        let persisted = crate::state::load_snapshot(&home.join("pool.json")).unwrap();
        assert!(
            persisted
                .accounts
                .iter()
                .find(|a| a.id == native.id)
                .unwrap()
                .usage
                .is_none()
        );
        let mut restored = native.clone();
        let fresh = UsageSnapshot {
            observed_at_secs: 7,
            five_hour: None,
            weekly: None,
            groups: vec![],
            earned_reset_available: false,
        };
        restored.usage = Some(fresh.clone());
        state.upsert_account(restored).await.unwrap();
        let snap = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing",
                bin.to_str().unwrap(),
                "missing",
            )
            .await
            .unwrap();
        assert_eq!(
            snap.accounts
                .iter()
                .find(|r| r.id == native.id)
                .unwrap()
                .usage
                .as_ref(),
            Some(&fresh),
            "an undated cache must not override the new payer's first meter"
        );
        fs::write(profile.join("status"), r#"{"loggedIn":false}"#).unwrap();
        let declined = state
            .claim_reset(
                &native.id,
                vapor_providers::codex_rpc::ClaimRequester::Unattended,
            )
            .await
            .unwrap();
        assert_eq!(declined.status, vapor_proto::ClaimResetStatus::Unavailable);
        assert_eq!(declined.source, "native:claude-browser");
        // Even a repeated hold with the same reason supersedes an earlier unhold.
        state
            .hold_account(&native.id, "maintenance".into())
            .await
            .unwrap();
        fs::write(profile.join("status"), original).unwrap();
        let release = profile.join("release");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&release)
                .status()
                .unwrap()
                .success()
        );
        let mut signal = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(release)
            .unwrap();
        for replace_profile in [false, true] {
            let unholder = state.clone();
            let id = native.id.clone();
            let mut pending =
                tokio::spawn(async move { unholder.unhold_account(&id).await.unwrap() });
            let entered = profile.join("entered");
            tokio::select! {
                _ = &mut pending => panic!("unhold finished before checking native auth"),
                _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("native check never started"),
                _ = until_exists(&entered) => {}
            }
            assert_eq!(
                state
                    .snapshot()
                    .await
                    .accounts
                    .iter()
                    .find(|r| r.id == native.id)
                    .unwrap()
                    .readiness,
                held
            );
            if replace_profile {
                let mut replacement = native.clone();
                replacement.config_dir = custom.config_dir.clone();
                replacement.readiness = AccountReadiness::SignedOut;
                state.upsert_account(replacement).await.unwrap();
            } else {
                state
                    .hold_account(&native.id, "maintenance".into())
                    .await
                    .unwrap();
            }
            std::io::Write::write_all(&mut signal, b"ok\n").unwrap();
            let row = pending.await.unwrap().unwrap();
            assert_eq!(
                row.readiness,
                if replace_profile {
                    AccountReadiness::SignedOut
                } else {
                    held.clone()
                }
            );
            fs::remove_file(entered).unwrap();
        }
        // A delayed negative status belongs to the enrollment that started the probe.
        state.upsert_account(native.clone()).await.unwrap();
        fs::write(profile.join("status"), r#"{"loggedIn":false}"#).unwrap();
        let refresh = state.clone();
        let root = home.clone();
        let mut pending = tokio::spawn(async move {
            refresh
                .probe_local_usage_with_home_and_bins(
                    &root,
                    "missing",
                    bin.to_str().unwrap(),
                    "missing",
                )
                .await
                .unwrap()
        });
        let entered = profile.join("entered");
        tokio::select! {
            _ = &mut pending => panic!("probe finished before checking native auth"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("native probe never started"),
            _ = until_exists(&entered) => {}
        }
        state.remove_account(&native.id, false).await.unwrap();
        state.upsert_account(native.clone()).await.unwrap();
        std::io::Write::write_all(&mut signal, b"ok\n").unwrap();
        let snapshot = pending.await.unwrap();
        assert_eq!(
            snapshot
                .accounts
                .iter()
                .find(|r| r.id == native.id)
                .unwrap()
                .readiness,
            AccountReadiness::Ready
        );
    }

    #[tokio::test]
    async fn daemon_state_probe_upserts_persists_and_broadcasts() {
        use crate::state::{DaemonState, load_snapshot};
        use vapor_core::RoutingPolicy;
        use vapor_proto::PoolEvent;

        let home = unique_temp_dir("state-probe");
        let vapor_cfg = home.join(".config/vapor");
        fs::create_dir_all(&vapor_cfg).unwrap();
        fs::write(
            vapor_cfg.join("usage.json"),
            r#"{
                "providers": {
                    "codex": {
                        "accounts": [
                            { "id": "work", "usedPercent": 20.0, "resetAt": 1700020000, "windowSeconds": 18000 }
                        ]
                    }
                }
            }"#,
        )
        .unwrap();

        let state_path = home.join("pool.json");
        let state = DaemonState::new(RoutingPolicy::default(), Some(state_path.clone()), None);
        state
            .upsert_account(codex_account(&home, "work"))
            .await
            .unwrap();

        let mut rx = state.subscribe();
        let snapshot = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "nonexistent-agy",
                "nonexistent-claude",
                "nonexistent-codex",
            )
            .await
            .unwrap();

        let updated = snapshot
            .accounts
            .iter()
            .find(|a| a.id == AccountId("codex:work".to_string()))
            .expect("codex:work in snapshot");
        assert_eq!(
            updated
                .usage
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(2_000)
        );

        let event = rx.try_recv().expect("AccountUpdated broadcast");
        match event {
            PoolEvent::AccountUpdated(rec) => {
                assert_eq!(rec.id, AccountId("codex:work".to_string()));
                assert_eq!(
                    rec.usage.as_ref().unwrap().five_hour.as_ref().unwrap().used,
                    BasisPoints(2_000)
                );
            }
            other => panic!("expected AccountUpdated, got {other:?}"),
        }

        let obs_event = rx.try_recv().expect("UsageObserved broadcast");
        match obs_event {
            PoolEvent::UsageObserved {
                account_id,
                provider,
                usage,
            } => {
                assert_eq!(account_id, AccountId("codex:work".to_string()));
                assert_eq!(provider, ProviderKind::Codex);
                assert_eq!(usage.five_hour.as_ref().unwrap().used, BasisPoints(2_000));
            }
            other => panic!("expected UsageObserved, got {other:?}"),
        }

        let persisted = load_snapshot(&state_path).expect("load persisted pool.json");
        assert_eq!(
            persisted.accounts[0]
                .usage
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(2_000)
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts mock CLI and app-server scripts (scripts/long-tests.sh)"]
    async fn probes_native_claude_and_codex_with_json_fallback() {
        let home = unique_temp_dir("native-probe");
        let vapor_cfg = home.join(".config/vapor");
        fs::create_dir_all(&vapor_cfg).unwrap();
        // Fallback usage.json has different percentages so we can distinguish native vs fallback.
        fs::write(
            vapor_cfg.join("usage.json"),
            r#"{
                "providers": {
                    "claude": {
                        "accounts": [
                            { "id": "native-c", "five_hour": { "usedPercent": 99.0 } }
                        ]
                    },
                    "codex": {
                        "accounts": [
                            { "id": "fallback-x", "five_hour": { "usedPercent": 88.0 } }
                        ]
                    }
                }
            }"#,
        )
        .unwrap();

        let fake_claude = home.join("fake-claude");
        vapor_test_support::write_executable(
            &fake_claude,
            r#"#!/bin/sh
printf '{"type":"result","subtype":"success","num_turns":0,"total_cost_usd":0,"result":"Current session: 42%% used (resets 4pm)\\nCurrent week (all models): 71%% used (resets Dec 10, 12pm)\\nCurrent week (fable): 100%% used"}'
"#,
            0o755,
        );

        let fake_codex = home.join("fake-codex");
        vapor_test_support::write_executable(
            &fake_codex,
            r#"#!/bin/sh
[ "$CODEX_HOME" = "${0%/*}/.codex" ] || exit 1
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":1,"result":{"userAgent":"mock-codex"}}\n'
      ;;
    *'"id":2'*)
      printf '{"id":2,"result":{"account":{"type":"chatgpt","accountId":"acct-1","email":"u@example.com"}}}\n'
      ;;
    *'"id":3'*)
      printf '{"id":3,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":15.5,"resetsAt":1700010000,"windowDurationMins":300},"secondary":{"usedPercent":30.0,"resetsAt":1700500000,"windowDurationMins":10080}}}}\n'
      ;;
    *'"id":4'*)
      printf '{"id":4,"result":{"account":{"type":"chatgpt","accountId":"acct-1","email":"u@example.com"}}}\n'
      ;;
  esac
done
"#,
            0o755,
        );

        let accounts = vec![
            sample_account("claude:native-c", "native-c", ProviderKind::Claude),
            codex_account(&home, "native-x"),
        ];

        // 1. Native Claude and Codex succeed and take precedence over usage.json.
        let updated = probe_local_usage_with_bins(
            &accounts,
            &home,
            1_700_000_000,
            "nonexistent-agy",
            fake_claude.to_str().unwrap(),
            fake_codex.to_str().unwrap(),
        )
        .await;
        assert_eq!(updated.len(), 2);

        let claude = updated
            .iter()
            .find(|a| a.id == AccountId("claude:native-c".to_string()))
            .unwrap();
        assert_eq!(
            claude
                .usage
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(4_200)
        );
        assert_eq!(
            claude.usage.as_ref().unwrap().weekly.as_ref().unwrap().used,
            BasisPoints(7_100)
        );
        assert_eq!(claude.usage.as_ref().unwrap().groups.len(), 1);
        assert!(vapor_providers::claude_usage::model_limit(
            claude,
            Some("fable"),
            1_700_000_000
        ));
        assert!(!vapor_providers::claude_usage::account_limit(
            claude,
            1_700_000_000
        ));

        let codex = updated
            .iter()
            .find(|a| a.id == AccountId("codex:native-x".to_string()))
            .unwrap();
        assert_eq!(
            codex
                .usage
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(1_550)
        );
        assert_eq!(
            codex.usage.as_ref().unwrap().weekly.as_ref().unwrap().used,
            BasisPoints(3_000)
        );

        // 2. When codex binary is missing, gracefully falls back to usage.json.
        let fallback_accounts = vec![codex_account(&home, "fallback-x")];
        let fallback = probe_local_usage_with_bins(
            &fallback_accounts,
            &home,
            1_700_000_000,
            "nonexistent-agy",
            "nonexistent-claude",
            "nonexistent-codex",
        )
        .await;
        assert_eq!(fallback.len(), 1);
        assert_eq!(
            fallback[0]
                .usage
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(8_800)
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: polls until six script processes overlap (scripts/long-tests.sh)"]
    async fn probes_multiple_accounts_concurrently() {
        let home = unique_temp_dir("concurrent-probe");
        let slow_claude = home.join("slow-claude");
        vapor_test_support::write_executable(
            &slow_claude,
            r#"#!/bin/sh
# A successful result proves that all six native probes overlapped.
dir=${0%/*}
: > "$dir/started.$$"
attempt=0
while :; do
    set -- "$dir"/started.*
    [ "$#" -eq 6 ] && break
    [ ! -f "$dir/timed-out" ] || exit 1
    attempt=$((attempt+1))
    if [ "$attempt" -gt 150 ]; then
        : > "$dir/timed-out"
        exit 1
    fi
    sleep 0.02
done
printf '{"type":"result","subtype":"success","num_turns":0,"total_cost_usd":0,"result":"Current session: 25%% used (resets 4pm)\\nCurrent week (all models): 50%% used (resets Dec 10, 12pm)"}'
"#,
            0o755,
        );

        let accounts: Vec<AccountRecord> = (0..6)
            .map(|i| {
                sample_account(
                    &format!("claude:acct-{i}"),
                    &format!("acct-{i}"),
                    ProviderKind::Claude,
                )
            })
            .collect();

        let updated = probe_local_usage_with_bins(
            &accounts,
            &home,
            1_700_000_000,
            "nonexistent-agy",
            slow_claude.to_str().unwrap(),
            "nonexistent-codex",
        )
        .await;

        assert_eq!(updated.len(), 6);
        for (i, acc) in updated.iter().enumerate() {
            assert_eq!(acc.id, AccountId(format!("claude:acct-{i}")));
        }
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn stale_codex_session_limit_clears_only_on_different_open_window() {
        let now = 1_797_264_777;
        let limit_seen = AccountReadiness::Limited {
            resets_at_secs: Some(1_797_656_435),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        let open_other = UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(9_700),
                resets_at_secs: Some(1_797_656_099),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        };
        let mut capped_week = open_other.clone();
        let weekly = capped_week.weekly.as_mut().unwrap();
        weekly.used = BasisPoints::FULL;
        weekly.resets_at_secs = Some(1_797_656_435);
        assert!(!stale_codex_session_limit(
            &limit_seen,
            None,
            &open_other,
            now
        ));
        assert!(stale_codex_session_limit(
            &limit_seen,
            Some(&capped_week),
            &open_other,
            now
        ));

        // Same window (exact or within 60s clock/rounding jitter) must never clear.
        let same_window = UsageSnapshot {
            weekly: Some(QuotaWindow {
                used: BasisPoints(9_700),
                resets_at_secs: Some(1_797_656_435),
                window_secs: 604_800,
            }),
            ..open_other.clone()
        };
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&capped_week),
            &same_window,
            now
        ));
        let jittered_window = UsageSnapshot {
            weekly: Some(QuotaWindow {
                used: BasisPoints(9_700),
                resets_at_secs: Some(1_797_656_435 + 45),
                window_secs: 604_800,
            }),
            ..open_other.clone()
        };
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&capped_week),
            &jittered_window,
            now
        ));

        // An open weekly meter cannot clear a session limit without a fresh primary reset.
        for reset in [None, Some(now - 1), Some(now)] {
            let mut partial = open_other.clone();
            partial.five_hour = Some(QuotaWindow {
                used: BasisPoints(2_000),
                resets_at_secs: reset,
                window_secs: FIVE_HOUR_WINDOW_SECS,
            });
            assert!(!stale_codex_session_limit(
                &limit_seen,
                Some(&capped_week),
                &partial,
                now
            ));
        }

        // A session limit can end before the next reset an open meter names.
        let mut account = sample_account("codex:default", "Default", ProviderKind::Codex);
        account.usage = Some(open_other.clone());
        let until = vapor_core::ranking::limit_seen_until(&account, now);
        assert!(until < open_other.weekly.as_ref().unwrap().resets_at_secs.unwrap());
        let one_hour_fallback = AccountReadiness::Limited {
            resets_at_secs: Some(until),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        for at in [now, now + 1] {
            let mut fresh = open_other.clone();
            fresh.observed_at_secs = at;
            assert!(!stale_codex_session_limit(
                &one_hour_fallback,
                account.usage.as_ref(),
                &fresh,
                at
            ));
        }

        // A real short (< 1h remaining) full window from previous usage does clear when replaced.
        let short_full_prev = UsageSnapshot {
            observed_at_secs: now - 60,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 1_800),
                window_secs: 18_000,
            }),
            weekly: None,
            groups: Vec::new(),
            earned_reset_available: false,
        };
        let short_limit = AccountReadiness::Limited {
            resets_at_secs: Some(now + 1_800),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        // A weekly reading alone cannot replace a missing five-hour meter.
        assert!(!stale_codex_session_limit(
            &short_limit,
            Some(&short_full_prev),
            &open_other,
            now
        ));
        let mut renewed = short_full_prev.clone();
        renewed.observed_at_secs = now;
        let primary = renewed.five_hour.as_mut().unwrap();
        primary.used = BasisPoints(2_000);
        primary.resets_at_secs = Some(now + 12_000);
        assert!(stale_codex_session_limit(
            &short_limit,
            Some(&short_full_prev),
            &renewed,
            now
        ));

        // A missing primary leaves the same weekly meter on this and later probes.
        let mut both = open_other.clone();
        both.five_hour = Some(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(1_797_656_435),
            window_secs: FIVE_HOUR_WINDOW_SECS,
        });
        for previous in [&both, &open_other] {
            assert!(!stale_codex_session_limit(
                &limit_seen,
                Some(previous),
                &open_other,
                now
            ));
        }

        // Per-model group limits must never be cleared while any group window is full or matches.
        let full_group = UsageSnapshot {
            groups: vec![vapor_proto::QuotaGroup {
                name: "Codex-Spark".into(),
                models: vec!["gpt-5.3-codex-spark".into()],
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::FULL,
                    resets_at_secs: Some(1_797_656_435),
                    window_secs: 18_000,
                }),
                weekly: None,
            }],
            ..open_other.clone()
        };
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&capped_week),
            &full_group,
            now
        ));

        // The weekly meter can renew while a different meter remains capped.
        let mut rolling = open_other.clone();
        rolling.weekly.as_mut().unwrap().resets_at_secs = Some(now + 10);
        let mut after = rolling.clone();
        after.observed_at_secs = now + 11;
        after.weekly.as_mut().unwrap().resets_at_secs = Some(now + 604_810);
        let mut capped_primary = rolling.clone();
        capped_primary.five_hour.clone_from(&both.five_hour);
        let mut capped_group = rolling.clone();
        capped_group.groups.clone_from(&full_group.groups);
        for prior in [&capped_primary, &capped_group, &rolling] {
            assert!(!stale_codex_session_limit(
                &limit_seen,
                Some(prior),
                &after,
                now + 11
            ));
        }

        // A model cap survives even if the ordinary meter also changed.
        let mut both_capped = capped_week.clone();
        both_capped.groups.clone_from(&full_group.groups);
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&both_capped),
            &open_other,
            now
        ));

        let full_other = UsageSnapshot {
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(1_797_656_099),
                window_secs: 604_800,
            }),
            ..open_other.clone()
        };
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&capped_week),
            &full_other,
            now
        ));

        let operator_hold = AccountReadiness::Limited {
            resets_at_secs: Some(1_797_656_435),
            reason: "Held until reset: weekly limit hit".into(),
        };
        assert!(!stale_codex_session_limit(
            &operator_hold,
            Some(&capped_week),
            &open_other,
            now
        ));

        // A confirmed fresh 0%-used cycle resetting strictly after a long cooldown clears
        // even when prior usage was <100%, already updated to 0%, or absent.
        let fresh_zero_cycle = UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::ZERO,
                resets_at_secs: Some(1_797_943_593),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        };
        assert!(stale_codex_session_limit(
            &limit_seen,
            Some(&open_other),
            &fresh_zero_cycle,
            now
        ));
        assert!(stale_codex_session_limit(
            &limit_seen,
            Some(&fresh_zero_cycle),
            &fresh_zero_cycle,
            now
        ));
        assert!(stale_codex_session_limit(
            &limit_seen,
            None,
            &fresh_zero_cycle,
            now
        ));
        // Still refuses to clear a <=1h fallback cooldown, a dropped primary/weekly window,
        // a capped model group, or an operator timed hold.
        assert!(!stale_codex_session_limit(
            &one_hour_fallback,
            Some(&open_other),
            &fresh_zero_cycle,
            now
        ));
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&both),
            &fresh_zero_cycle,
            now
        ));
        assert!(!stale_codex_session_limit(
            &limit_seen,
            Some(&both_capped),
            &fresh_zero_cycle,
            now
        ));
        assert!(!stale_codex_session_limit(
            &operator_hold,
            Some(&open_other),
            &fresh_zero_cycle,
            now
        ));

        // Dropping a capped weekly window while returning an open five-hour window
        // must never clear an active weekly cooldown.
        let weekly_capped_with_open_five = UsageSnapshot {
            observed_at_secs: now - 60,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::ZERO,
                resets_at_secs: Some(now + 18_000),
                window_secs: FIVE_HOUR_WINDOW_SECS,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 7_200),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        };
        let weekly_limit = AccountReadiness::Limited {
            resets_at_secs: Some(now + 7_200),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        let partial_five_only = UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::ZERO,
                resets_at_secs: Some(now + 18_000),
                window_secs: FIVE_HOUR_WINDOW_SECS,
            }),
            weekly: None,
            groups: Vec::new(),
            earned_reset_available: false,
        };
        assert!(!stale_codex_session_limit(
            &weekly_limit,
            Some(&weekly_capped_with_open_five),
            &partial_five_only,
            now
        ));

        // Across consecutive partial probes that drop five_hour or capped model groups,
        // carrying forward unreplaced limit windows keeps Probe 2 from bypassing the guard.
        for prior in [&both, &both_capped] {
            assert!(!stale_codex_session_limit(
                &limit_seen,
                Some(prior),
                &fresh_zero_cycle,
                now
            ));
            let mut after_probe1 = fresh_zero_cycle.clone();
            preserve_unreplaced_limit_windows(Some(prior), &mut after_probe1, now);
            assert!(
                !stale_codex_session_limit(
                    &limit_seen,
                    Some(&after_probe1),
                    &fresh_zero_cycle,
                    now + 120
                ),
                "Probe 2 must still see the carried-forward capped window or group"
            );
        }
    }

    #[tokio::test]
    async fn codex_profile_probe_populates_native_login_and_records_probe_diagnostics() {
        let home = unique_temp_dir("codex-login-and-diag");
        let profile_dir = home.join(".config/vapor/profiles/codex/codex-5");
        fs::create_dir_all(&profile_dir).unwrap();
        fs::write(profile_dir.join("auth.json"), "{}\n").unwrap();
        let now = crate::state::DaemonState::now_secs();
        let new_reset = now + 604_800;
        let call_log = home.join("codex-calls.log");
        let codex_bin = home.join("mock-codex");
        vapor_test_support::write_executable(
            &codex_bin,
            format!(
                r#"#!/bin/sh
printf 'call\n' >> "{call_log}"
while IFS= read -r line; do
    case "$line" in '{{"id":'[0-9]*) ;; *) continue ;; esac
    id=${{line#'{{"id":'}}
    id=${{id%%,*}}
    case "$line" in
    *'"method":"initialize"'*) reply='"result":{{}}' ;;
    *'"method":"account/read"'*)
        reply='"result":{{"account":{{"type":"chatgpt","email":"builder@example.test","planType":"promax"}}}}' ;;
    *'"method":"account/rateLimits/read"'*)
        reply='"result":{{"rateLimits":{{"primary":{{"usedPercent":0,"windowDurationMins":10080,"resetsAt":{new_reset}}}}},"ordinaryUsageAllowed":true,"rateLimitResetCredits":{{"availableCount":0,"credits":[]}}}}' ;;
    *) printf '{{"id":%s}}\n' "$id"; continue ;;
    esac
    printf '{{"id":%s,%s}}\n' "$id" "$reply"
done
"#,
                call_log = call_log.display(),
            ),
            0o755,
        );

        let state = crate::state::DaemonState::new(Default::default(), None, None);
        let mut account = sample_account("codex:codex-5", "codex-5", ProviderKind::Codex);
        account.config_dir = Some(profile_dir.to_string_lossy().into_owned());
        account.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 10_000),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        state.upsert_account(account.clone()).await.unwrap();

        // Failing probe records diagnostics visible in health_comparison_report.
        let _ = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                "missing-claude",
                "nonexistent-codex-binary",
            )
            .await
            .unwrap();
        let health_err = state
            .health_comparison_report(Some(ProviderKind::Codex))
            .await;
        let row = health_err
            .harnesses
            .iter()
            .find(|h| h.account_id == account.id)
            .unwrap();
        assert_eq!(row.probe_consecutive_failures, Some(1));
        assert_eq!(
            row.last_probe_error.as_deref(),
            Some("CLI binary unavailable or failed to start")
        );

        // Classify probe errors without leaking secrets, stderr bodies, or ANSI/bidi sequences.
        let leaky_stderr = "claude /usage probe failed with status exit status: 2: \
            Authorization: Bearer sk-ant-api03-SECRETTOKEN \x1b[31mred\x1b[0m \u{202E}eyJhbGciOiJIUzI1NiJ9";
        let classified_exit = crate::state::classify_probe_error(leaky_stderr);
        assert_eq!(classified_exit, "CLI exited with status 2");
        assert!(!classified_exit.contains("SECRETTOKEN"));
        assert!(!classified_exit.contains("eyJ"));
        assert!(!classified_exit.contains('\x1b'));
        assert!(!classified_exit.contains('\u{202E}'));

        let leaky_rpc = "codex app-server JSON-RPC error code -32603: Bearer top-secret-jwt";
        let classified_rpc = crate::state::classify_probe_error(leaky_rpc);
        assert_eq!(
            classified_rpc,
            "app-server returned JSON-RPC error (-32603)"
        );
        assert!(!classified_rpc.contains("top-secret-jwt"));

        assert_eq!(
            crate::state::classify_probe_error("claude /usage probe timed out after 15000ms"),
            "usage probe timed out after 15s"
        );

        // Successful probe clears diagnostics, clears the stale 0%-used cooldown,
        // and populates email + plan on the Vapor-created profile in a single app-server call.
        let _ = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                "missing-claude",
                codex_bin.to_str().unwrap(),
            )
            .await
            .unwrap();
        let calls = fs::read_to_string(&call_log).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "successful native probe must reuse its login reading without a duplicate app-server launch"
        );
        let local = state.local_snapshot().await;
        let presented = local.accounts.iter().find(|a| a.id == account.id).unwrap();
        assert_eq!(presented.readiness, AccountReadiness::Ready);
        assert_eq!(presented.label, "builder@example.test");
        assert_eq!(
            presented.facets["vapor-native-login"]["email"],
            "builder@example.test"
        );
        assert_eq!(presented.facets["vapor-native-login"]["plan"], "promax");

        let health_ok = state
            .health_comparison_report(Some(ProviderKind::Codex))
            .await;
        let row = health_ok
            .harnesses
            .iter()
            .find(|h| h.account_id == account.id)
            .unwrap();
        assert_eq!(row.probe_consecutive_failures, None);
        assert_eq!(row.last_probe_error, None);
        assert!(row.last_probe_attempt_secs.is_some());

        let _ = fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn native_codex_probe_recognizes_a_replaced_weekly_meter() {
        let home = unique_temp_dir("codex-stale-limit");
        let codex_dir = home.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let codex_bin = home.join("mock-codex");
        vapor_test_support::write_executable(
            &codex_bin,
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) reply='"result":{}' ;;
    *'"method":"account/read"'*)
        reply='"result":{"account":{"type":"chatgpt","email":"switched@example.test","planType":"promax"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        reply='"result":{"rateLimits":{"primary":{"usedPercent":97,"windowDurationMins":10080,"resetsAt":1899999111}},"ordinaryUsageAllowed":true,"rateLimitResetCredits":{"availableCount":0,"credits":[]}}' ;;
    *) printf '{"id":%s}\n' "$id"; continue ;;
    esac
    printf '{"id":%s,%s}\n' "$id" "$reply"
done
"#,
            0o755,
        );

        let state = crate::state::DaemonState::new(Default::default(), None, None);
        let mut account = sample_account("codex:default", "Codex (default)", ProviderKind::Codex);
        account.config_dir = Some(codex_dir.to_string_lossy().into_owned());
        account.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(1_899_999_999),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        account.usage = Some(UsageSnapshot {
            observed_at_secs: 1_797_264_777,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(1_899_999_999),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        });
        state.upsert_account(account.clone()).await.unwrap();
        assert!(matches!(
            state.account(&account.id).await.unwrap().readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(1_899_999_999),
                ..
            }
        ));

        let snap = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                "missing-claude",
                codex_bin.to_str().unwrap(),
            )
            .await
            .unwrap();
        let refreshed = snap.accounts.iter().find(|a| a.id == account.id).unwrap();
        assert_eq!(refreshed.readiness, AccountReadiness::Ready);
        assert_eq!(
            refreshed
                .usage
                .as_ref()
                .and_then(|u| u.weekly.as_ref())
                .map(|w| (w.used, w.resets_at_secs)),
            Some((BasisPoints(9_700), Some(1_899_999_111)))
        );

        let _ = fs::remove_dir_all(&home);
    }
}
