// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local best-effort usage prober for `vapord` (`POST /v1/probe`).
//!
//! - For [`ProviderKind::Antigravity`]: runs `agy usage --json` with
//!   `AGY_CLI_DISABLE_AUTO_UPDATE=true`, parsing output via
//!   [`vapor_providers::antigravity::parse_agy_usage_json`].
//! - For [`ProviderKind::Claude`]: takes what the client itself wrote down about its limits
//!   ([`vapor_providers::claude_usage::written`]), and runs its zero-turn `/usage` when that
//!   is missing or more than a few minutes old.
//! - For [`ProviderKind::Codex`]: runs native `app-server` JSON-RPC probing via
//!   [`vapor_providers::codex_rpc::probe_codex_usage_sync`].
//! - For [`ProviderKind::Grok`]: checks the same subscription around the usage and
//!   model readings with [`vapor_providers::grok::probe`].
//!
//! Claude and Codex fall back to `<home_dir>/.config/vapor/usage.json`.

use crate::signins::{Login, Profile};
use crate::trail::Identity;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use vapor_providers::model_cache::ObservedCatalog;

use serde_json::Value;
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};
use vapor_proto::{
    AccountId, AccountRecord, BasisPoints, PoolSnapshot, ProviderKind, QuotaWindow, UsageSnapshot,
};
#[cfg(test)]
use vapor_providers::antigravity::parse_agy_usage_json;
use vapor_providers::antigravity::{
    FIVE_HOUR_WINDOW_SECS, WEEKLY_WINDOW_SECS, parse_agy_usage_report,
};
use vapor_providers::claude_usage::{ClaudeUsageReport, SummaryWindows, probe_claude_usage_sync};
use vapor_providers::codex_rpc::{SIGNED_OUT, no_reading, probe_codex_usage_sync};
use vapor_providers::reset_eligibility::{MeterChange, meter_change, session_renewed};
use vapor_store::locks::Mutex;

/// A client usually answers in one to three seconds, and in over ten on a Mac that builds and
/// tests in other windows.
const NATIVE_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a pass waits for one login in all. On a Mac that builds in other windows, the two
/// questions about the sign-in take seven seconds each and the reading eleven.
const LOGIN_WITHIN: Duration = Duration::from_secs(60);
const RESET_JITTER_SECS: u64 = 60;

/// Probes local usage for enrolled accounts and returns only the accounts whose usage
/// snapshot was updated.
pub async fn probe_local_usage(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
) -> Vec<AccountRecord> {
    probe_with_programs(accounts, home_dir, now_secs, &Programs::installed()).await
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
    probe_with_programs(
        accounts,
        home_dir,
        now_secs,
        &programs(agy_bin, claude_bin, codex_bin),
    )
    .await
}

async fn probe_with_programs(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
    programs: &Programs,
) -> Vec<AccountRecord> {
    probe_observations(
        accounts,
        home_dir,
        now_secs,
        programs,
        ProbeScope::default(),
    )
    .await
    .observations
    .into_iter()
    .map(|reading| {
        let mut account = reading.account;
        if reading.renewed && !vapor_core::ranking::operator_hold(&account.readiness) {
            account.readiness = vapor_core::lease::provider_readiness(&account).into_owned();
        }
        account
    })
    .collect()
}

/// What one probe pass read of each local Claude profile's sign-in: the harness and
/// when its sign-in expires, or `None` when it is signed out or does not say.
pub(crate) type LoginReadings = Vec<(AccountId, Option<vapor_providers::claude_login::Expiry>)>;

/// What one probe pass found.
#[derive(Default)]
pub(crate) struct Pass {
    pub observations: Vec<Observation>,
    pub logins: LoginReadings,
    /// Why a login has no new reading, in words for the person.
    pub trouble: BTreeMap<AccountId, String>,
}

/// Logs and events leave out an ID that is the person's address.
pub(crate) fn log_id(id: &AccountId) -> &str {
    if id.0.contains('@') {
        "[redacted]"
    } else {
        &id.0
    }
}

/// Why logins had no new reading when Vapor last asked them.
#[derive(Default)]
pub(crate) struct Trouble(Mutex<BTreeMap<AccountId, String>>);

impl Trouble {
    /// `asked` names the logins of a pass over some of them.
    pub(crate) fn note(
        &self,
        found: BTreeMap<AccountId, String>,
        asked: Option<&BTreeSet<AccountId>>,
    ) {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for (id, why) in &found {
            if known.get(id) != Some(why) {
                eprintln!("vapord: no new usage reading for {}: {why}", log_id(id));
            }
        }
        known.retain(|id, _| asked.is_some_and(|asked| !asked.contains(id)));
        known.extend(found);
    }

    // The last usage request can fail while an older reading remains.
    // Use the same evidence for local diagnostics and a waiting worker.
    pub(crate) fn refresh_failures(
        &self,
        host: &vapor_proto::HostId,
    ) -> impl Fn(&AccountRecord) -> bool {
        use vapor_proto::AccountReadiness;
        let failures = self.all();
        move |row| {
            let Some(why) = failures.get(&row.id) else {
                return false;
            };
            if !crate::trail::local_enrollment(row, host) {
                return false;
            }
            match &row.readiness {
                AccountReadiness::Ready => true,
                // A failed private meter check can leave the previous
                // unverified state in place until both identity checks pass.
                AccountReadiness::Limited { .. }
                    if row.provider == ProviderKind::Antigravity && row.has_agy_profile() =>
                {
                    row.readiness == unverified_agy()
                }
                // Grok suspends routing while it cannot verify a subscription.
                // A real limit, sign-out or billing restriction takes precedence.
                AccountReadiness::Limited {
                    reason,
                    resets_at_secs: None,
                } if row.provider == ProviderKind::Grok => {
                    reason == vapor_providers::grok::UNVERIFIED && why == reason
                }
                _ => false,
            }
        }
    }

    pub(crate) fn all(&self) -> BTreeMap<AccountId, String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Who each Claude login's last reading is for. Without this, the limits of one account pass
/// to the next one that signs in there. `pool.json` has it beside the readings.
#[derive(Default)]
pub(crate) struct Payers {
    last: Mutex<BTreeMap<AccountId, String>>,
    released: Mutex<BTreeSet<AccountId>>,
}

impl Payers {
    const KEY: &str = "usage_payers";
    const RELEASED: &str = "usage_needs_request";

    fn known(&self) -> vapor_store::locks::MutexGuard<'_, BTreeMap<AccountId, String>> {
        self.last.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn released(&self) -> vapor_store::locks::MutexGuard<'_, BTreeSet<AccountId>> {
        self.released.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn require_fresh(&self, id: &AccountId) {
        self.released().insert(id.clone());
    }

    /// Whether another account than before is known to have signed in.
    pub(crate) fn note(&self, id: &AccountId, payer: Option<String>) -> bool {
        let last = self.known().remove(id);
        let Some(payer) = payer else { return false };
        self.released().remove(id);
        let switched = last.is_some_and(|last| last != payer);
        self.known().insert(id.clone(), payer);
        switched
    }

    pub(crate) fn restore(&self, pool: &PoolSnapshot) {
        if let Some(saved) = pool.metadata.get(Self::KEY)
            && let Ok(saved) = serde_json::from_str(saved)
        {
            *self.known() = saved;
        }
        if let Some(saved) = pool.metadata.get(Self::RELEASED)
            && let Ok(saved) = serde_json::from_str(saved)
        {
            *self.released() = saved;
        }
    }

    pub(crate) fn save(&self, pool: &mut PoolSnapshot) {
        let mut known = self.known();
        known.retain(|id, _| pool.accounts.iter().any(|row| row.id == *id));
        if !known.is_empty() {
            let known = serde_json::json!(*known).to_string();
            pool.metadata.insert(Self::KEY.into(), known);
        }
        let mut released = self.released();
        released.retain(|id| pool.accounts.iter().any(|row| row.id == *id));
        pool.metadata.remove(Self::RELEASED);
        if !released.is_empty() {
            pool.metadata.insert(
                Self::RELEASED.into(),
                serde_json::json!(*released).to_string(),
            );
        }
    }
}

/// The account in the answer of `claude auth status`, without its name.
pub(crate) fn payer(status: &Value) -> Option<String> {
    if status["loggedIn"] != true || status["orgId"].as_str()?.trim().is_empty() {
        return None;
    }
    let account =
        ["accountId", "orgId", "email", "authMethod", "apiProvider"].map(|part| &status[part]);
    let account = serde_json::json!(account).to_string().to_lowercase();
    Some(vapor_providers::trail::account_key(
        ProviderKind::Claude,
        &account,
    ))
}

#[derive(Default)]
pub(crate) struct ProbeScope<'a> {
    pub collect_identity: bool,
    /// An explicit request cannot use a reading saved before the call.
    pub refresh: bool,
    /// Limit native calls without changing which profiles share a login
    /// or how many Antigravity slots are enrolled.
    pub rotation: Option<&'a BTreeSet<AccountId>>,
    pub payers: Option<&'a Payers>,
    pub plans: Option<&'a crate::home::usage::plans::Plans>,
}

pub(crate) struct Observation {
    pub account: AccountRecord,
    pub catalog: Option<ObservedCatalog>,
    pub model_usage: Option<vapor_proto::ModelUsage>,
    pub identity: Option<Identity>,
    /// A native shared usage response carried quotas and no identity fields.
    pub anonymous_agy: bool,
    /// Local continuity can survive a missing Trail payer. It never authorizes spending.
    pub subscription: Option<String>,
    pub codex_plan: Option<(String, Option<String>)>,
    pub native: bool,
    /// The client confirmed a drop in use after the session reached a limit.
    pub renewed: bool,
    pub login: Option<Login>,
    /// From this native reading and its two matching subscription checks only.
    pub summary_windows: Option<SummaryWindows>,
    /// The same native Codex probe confirmed a subscription with no paid credits.
    pub codex_included: bool,
    /// For [`Payers`].
    pub payer: Option<String>,
    /// When each reset that a Codex login has banked expires, from a native reading.
    pub banked: Option<Vec<Option<u64>>>,
}

impl Observation {
    fn without_meter(account: AccountRecord) -> Self {
        Self {
            model_usage: None,
            catalog: (account.provider == ProviderKind::Grok)
                .then(|| ObservedCatalog::new(&account, vec![])),
            account,
            identity: None,
            anonymous_agy: false,
            subscription: None,
            codex_plan: None,
            native: false,
            renewed: false,
            login: None,
            summary_windows: None,
            codex_included: false,
            payer: None,
            banked: None,
        }
    }
}

/// Take the same executable for all checks of a login in one pass.
/// Installation and overrides are independent of the probe's call sites.
pub(crate) struct Programs(BTreeMap<ProviderKind, String>);

impl Programs {
    pub(crate) fn installed() -> Self {
        Self(
            ProviderKind::ALL
                .map(|kind| (kind, vapor_providers::program(kind)))
                .into(),
        )
    }

    pub(crate) fn get(&self, kind: ProviderKind) -> &str {
        self.0.get(&kind).map_or(kind.command(), String::as_str)
    }

    fn with(mut self, kind: ProviderKind, bin: &str) -> Self {
        self.0.insert(kind, bin.to_owned());
        self
    }
}

// Preserve the public probe_local_usage_with_bins interface.
pub(crate) fn programs(agy: &str, claude: &str, codex: &str) -> Programs {
    Programs::installed()
        .with(ProviderKind::Antigravity, agy)
        .with(ProviderKind::Claude, claude)
        .with(ProviderKind::Codex, codex)
}

/// Only native evidence can link a reading to a billing identity. The legacy capacity
/// file remains useful to the pool but cannot bind Trail meters to a signed-in seat.
pub(crate) async fn probe_observations(
    accounts: &[AccountRecord],
    home_dir: &Path,
    now_secs: u64,
    programs: &Programs,
    scope: ProbeScope<'_>,
) -> Pass {
    if accounts.is_empty() {
        return Pass::default();
    }
    let logins: Arc<Mutex<LoginReadings>> = Arc::default();
    let trouble: Arc<Mutex<BTreeMap<AccountId, String>>> = Arc::default();
    let ProbeScope {
        collect_identity,
        refresh,
        rotation,
        payers,
        plans,
    } = scope;
    let capacity = Arc::new(if rotation.is_none() && !refresh {
        load_vapor_usage_json(home_dir)
    } else {
        None
    });
    let mut jobs = JoinSet::new();
    let end = Instant::now() + LOGIN_WITHIN;
    // Only the daemon pairs the host meter with a status line before
    // committing it. A meter-only caller cannot identify a named login.
    let agy_owner = antigravity_meter_owner(accounts.iter())
        .filter(|row| collect_identity || crate::agy_login::registered(row).is_none())
        .map(|row| &row.id);
    // A helper can consult the OS user's keychain even if given a different home.
    let show_logins = collect_identity
        && (cfg!(test) || std::env::var_os("HOME").is_some_and(|own| Path::new(&own) == home_dir));
    for (idx, account) in accounts.iter().cloned().enumerate() {
        if rotation.is_some_and(|ids| !ids.contains(&account.id))
            || vapor_providers::onboarding::is_retired_managed_codex(&account)
        {
            continue;
        }
        let fallback = Arc::clone(&capacity);
        if account.provider == ProviderKind::Antigravity
            && !account.has_agy_profile()
            && Some(&account.id) != agy_owner
        {
            continue;
        }
        let bin = programs.get(account.provider).to_owned();
        let unique_profile = account.config_dir.as_ref().is_some_and(|dir| {
            accounts
                .iter()
                .filter(|a| a.provider == account.provider && a.config_dir.as_ref() == Some(dir))
                .count()
                == 1
        });
        let private_home = account.has_agy_profile().then(|| home_dir.to_owned());
        let local_claude =
            vapor_providers::claude_auth::enrolled_profile(&account, home_dir).is_some();
        // A harness enrolled with no directory answers for the client's default profile.
        let default_claude = vapor_providers::claude_auth::enrolled_default(&account, home_dir);
        let folder = account
            .config_dir
            .as_deref()
            .map(PathBuf::from)
            .or_else(vapor_providers::claude_auth::inherited_profile)
            .unwrap_or_else(|| home_dir.join(".claude"));
        let logins = Arc::clone(&logins);
        let trouble = Arc::clone(&trouble);
        let id = account.id.clone();
        let last_payer = payers.and_then(|payers| payers.known().get(&id).cloned());
        let last_plan = plans.and_then(|plans| plans.stamp(&id));
        let direct = refresh || payers.is_some_and(|payers| payers.released().contains(&id));
        let failed = move |why: &str| {
            let mut trouble = trouble.lock().unwrap_or_else(|e| e.into_inner());
            trouble.insert(id.clone(), why.to_owned());
        };
        jobs.spawn(async move {
            let mut account = account;
            let mut fallback = fallback.as_ref().as_ref();
            let mut readiness_changed = false;
            let mut catalog = None;
            let mut model_usage = None;
            let mut allows_usage = false;
            let mut summary_windows = None;
            let mut codex_included = false;
            let mut banked = None;
            let mut login = None;
            let mut signed_in = None;
            let mut subscription = None;
            let mut anonymous_agy = false;
            let mut codex_plan = None;
            let stamp_for = |key: &str, plan: Option<&str>| {
                crate::home::usage::plans::fingerprint(account.provider, key, plan)
            };
            let mut same_payer = false;
            let stamp = if show_logins && unique_profile {
                Profile::read(&account)
            } else {
                None
            };
            let profile = account.config_dir.as_deref().map(Path::new);
            let observed = match account.provider {
                ProviderKind::Grok => {
                    use vapor_proto::AccountReadiness;
                    use vapor_providers::grok;
                    // Never fill a failed subscription check from a cached capacity file.
                    fallback = None;
                    let enrolled = account.clone();
                    let poll = move || {
                        if !unique_profile {
                            return Err(grok::ProbeError::Unavailable(grok::UNVERIFIED.into()));
                        }
                        let binary = grok::verified_program(&bin)?;
                        grok::probe(&binary, &enrolled, now_secs, end.into_std())
                    };
                    let reading = timeout_at(end, crate::blocking::run(poll))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_else(|| {
                            Err(grok::ProbeError::Unavailable(grok::UNVERIFIED.into()))
                        });
                    let before = vapor_core::lease::provider_readiness(&account);
                    let recoverable = *before == AccountReadiness::SignedOut
                        || vapor_providers::interrupted::account_held(&account);
                    match reading {
                        Err(why) => {
                            failed(why.reason());
                            if *before != AccountReadiness::Ready && !recoverable {
                                return None;
                            }
                            account.readiness = match why {
                                grok::ProbeError::SignedOut => AccountReadiness::SignedOut,
                                _ if *before == AccountReadiness::SignedOut => {
                                    return None;
                                }
                                _ => AccountReadiness::Limited {
                                    reason: why.reason().into(),
                                    resets_at_secs: None,
                                },
                            };
                            account.usage = None;
                            return Some((idx, Observation::without_meter(account)));
                        }
                        Ok(reading) => {
                            catalog = Some(ObservedCatalog::new(&account, reading.models()));
                            model_usage = Some(vapor_proto::ModelUsage {
                                model: reading.release.id().into(),
                                additional_usage: reading.additional_usage,
                            });
                            let key = grok::binding(&account)?.to_owned();
                            let identity = Identity::from_key(key, Some(&reading.plan));
                            login = identity.as_ref().and_then(|seat| {
                                Login::confirmed(
                                    stamp,
                                    Some(&reading.email),
                                    seat,
                                    reading.usage.observed_at_secs,
                                )
                            });
                            // A verified meter can be displayed even when this
                            // login exceeds the billing cap. Keep it out of
                            // selection, reset detection, and forecast training.
                            if let Some(reason) = reading.blocked() {
                                failed(reason);
                                account.readiness = AccountReadiness::Limited {
                                    reason: reason.into(),
                                    resets_at_secs: None,
                                };
                                Some((reading.usage, None))
                            } else {
                                if recoverable {
                                    account.readiness = AccountReadiness::Ready;
                                }
                                allows_usage = true;
                                Some((reading.usage, identity))
                            }
                        }
                    }
                }
                ProviderKind::Claude => {
                    use vapor_proto::AccountReadiness;
                    use vapor_providers::claude_auth;
                    let scope = profile.filter(|p| {
                        local_claude || (unique_profile && p.is_absolute() && p.is_dir())
                    });
                    let sign_in = || async {
                        let status = async {
                            match scope {
                                Some(path) => crate::trail::claude_status(&bin, path).await,
                                None if default_claude => {
                                    crate::trail::claude_default_status(&bin).await
                                }
                                None => None,
                            }
                        };
                        timeout_at(end, status).await.ok().flatten()
                    };
                    let asked = Instant::now();
                    let before = sign_in().await;
                    // Leave the second question the time of the first, and a little more.
                    let until = end - asked.elapsed() - Duration::from_secs(2);
                    // The pool records the sign-in of these profiles.
                    let owns_login = local_claude || default_claude;
                    // Only a profile one harness owns can say whose sign-in expires.
                    if unique_profile && let Some(status) = before.as_ref() {
                        logins.lock().unwrap_or_else(|e| e.into_inner()).push((
                            account.id.clone(),
                            vapor_providers::claude_login::Expiry::from_status(status),
                        ));
                    }
                    let mut observed = claude_auth::readiness(before.as_ref());
                    let mut usage = None;
                    let mut identity = None;
                    let mut discard = owns_login && observed == AccountReadiness::SignedOut;
                    let readiness = vapor_core::lease::provider_readiness(&account);
                    if owns_login
                        && observed == claude_auth::unverified()
                        && (*readiness == AccountReadiness::SignedOut
                            || *readiness == claude_auth::unverified())
                    {
                        failed(NOT_SAID);
                        return None;
                    }
                    signed_in = before.as_ref().and_then(payer);
                    // An older pool may have no record of who used the previous meter.
                    same_payer = signed_in.is_some() && signed_in == last_payer;
                    // The legacy file names no payer. For a client we can ask, use it only
                    // while the account that supplied the previous meter is still signed in.
                    if direct
                        || (!same_payer
                            && (scope.is_some() || default_claude || last_payer.is_some()))
                    {
                        fallback = None;
                    }
                    if !discard && profile.is_none_or(Path::is_dir) {
                        let reading = match &before {
                            Some(status) if signed_in.is_some() => {
                                read_claude(
                                    &bin, &folder, &account, status, now_secs, until, direct,
                                )
                                .await
                            }
                            // Someone else could sign in while the client answers.
                            _ => Err(NOT_SAID.to_owned()),
                        };
                        if let Some(a) = &before
                            && (reading.is_ok() || fallback.is_some())
                        {
                            let after = sign_in().await;
                            observed = claude_auth::readiness(after.as_ref());
                            let confirmed = after.as_ref().and_then(payer);
                            if observed != AccountReadiness::SignedOut && confirmed.is_none() {
                                // Missing identity does not mean the person signed out.
                                failed(NOT_SAID);
                                return None;
                            }
                            discard = confirmed != signed_in;
                            if !discard
                                && reading.is_ok()
                                && let (Some(b), Some(key)) = (&after, &confirmed)
                            {
                                let plan = vapor_providers::trail::claude_plan(a);
                                if plan == vapor_providers::trail::claude_plan(b) {
                                    subscription = Some(stamp_for(key, plan));
                                }
                            }
                            if let (Ok(report), Some(b), Some(path)) = (&reading, &after, scope)
                                && !discard
                                && collect_identity
                                && unique_profile
                            {
                                identity = crate::trail::claude_identity(a, path).filter(|first| {
                                    Some(first) == crate::trail::claude_identity(b, path).as_ref()
                                });
                                if let Some(seat) = &identity {
                                    // Verified Ultra subscriptions can omit the session meter.
                                    // The CLI identifies the former Max 20x plan by its old tier.
                                    summary_windows = report.summary_windows.filter(|windows| {
                                        report.five_hour_limit_reset_offered == Some(false)
                                            && (matches!(windows, SummaryWindows::SessionAndWeek)
                                                || [a, b].iter().all(|status| {
                                                    status["apiProvider"] == "firstParty"
                                                        && status["subscriptionType"] == "max"
                                                        && status["planTier"] == "max_20x"
                                                }))
                                    });
                                    login = Login::confirmed(
                                        stamp,
                                        a["email"].as_str(),
                                        seat,
                                        report.snapshot.observed_at_secs,
                                    );
                                }
                            }
                        }
                        match reading {
                            Ok(report) => usage = Some(report.snapshot),
                            Err(why) => failed(&why),
                        }
                    }
                    if owns_login
                        && !discard
                        && usage.is_some()
                        && observed == AccountReadiness::Ready
                        && vapor_providers::interrupted::account_held(&account)
                    {
                        account.readiness = AccountReadiness::Ready;
                        readiness_changed = true;
                    } else if owns_login
                        && let Some(next) = claude_auth::updated(&readiness, &observed)
                    {
                        account.readiness = next;
                        readiness_changed = true;
                    }
                    // A cached historical meter cannot justify a restored login.
                    if discard && !owns_login {
                        // An independently managed row keeps its previous operator-owned state.
                        return None;
                    }
                    if discard || (readiness_changed && usage.is_none()) {
                        let had_usage = account.usage.take().is_some();
                        return (readiness_changed || had_usage)
                            .then_some((idx, Observation::without_meter(account)));
                    }
                    allows_usage = same_payer;
                    usage.map(|u| (u, identity))
                }
                ProviderKind::Codex => {
                    let folder = account.config_dir.as_deref();
                    let read = probe_codex_usage_native(&bin, folder, now_secs).await;
                    let signed_out = read.as_ref().is_err_and(|why| why == SIGNED_OUT);
                    if signed_out
                        && unique_profile
                        && *vapor_core::lease::provider_readiness(&account)
                            == vapor_proto::AccountReadiness::Ready
                    {
                        failed(SIGNED_OUT);
                        account.usage = None;
                        account.readiness = vapor_providers::onboarding::signed_out_of_codex();
                        return Some((idx, Observation::without_meter(account)));
                    }
                    // The RPC checks the account on both sides of the meter request.
                    // Neither a sign-in alone nor an empty response lifts a hold.
                    if vapor_providers::interrupted::account_held(&account)
                        && read.as_ref().is_ok_and(|r| {
                            r.verified_chatgpt
                                && (r.account_id.is_some() || r.email.is_some())
                                && (r.usage.five_hour.is_some() || r.usage.weekly.is_some())
                        })
                    {
                        account.readiness = vapor_proto::AccountReadiness::Ready;
                    }
                    read.map_err(|why| failed(&why)).ok().map(|r| {
                        let identity = if collect_identity
                            && unique_profile
                            && profile.is_some_and(|p| p.is_absolute() && p.is_dir())
                        {
                            crate::trail::codex_identity(&r)
                        } else {
                            None
                        };
                        allows_usage =
                            r.verified_chatgpt && r.ordinary_usage_allowed && !r.rate_limit_reached;
                        codex_included = allows_usage && r.included_only;
                        if unique_profile
                            && let Some(address) =
                                r.email.as_deref().and_then(vapor_proto::login_address)
                        {
                            // A conflict between the two account reads or the quota reply
                            // invalidates the cached label even if the profile file is unchanged.
                            let plan = r
                                .plan
                                .as_deref()
                                .filter(|_| r.verified_chatgpt)
                                .and_then(vapor_proto::login_plan_code);
                            if r.verified_chatgpt {
                                subscription = Some(stamp_for(&address.to_ascii_lowercase(), plan));
                            }
                            codex_plan = Some((address.to_owned(), plan.map(str::to_owned)));
                        }
                        let credits = r.available_credits.iter();
                        banked = Some(credits.map(|credit| credit.expires_at_secs).collect());
                        (r.usage, identity)
                    })
                }
                ProviderKind::Antigravity if account.has_agy_profile() => {
                    // A cached meter could come from a previous shared sign-in.
                    fallback = None;
                    let answer = if let Some(home) = private_home
                        && unique_profile
                        && account.agy_profile().is_some()
                    {
                        let read = probe_private_agy(&home, &bin, &account, now_secs);
                        timeout_at(end, read)
                            .await
                            .unwrap_or(Err(PrivateError::Unverified))
                    } else {
                        Err(PrivateError::Unverified)
                    };
                    match answer {
                        Ok(meter) => Some(meter),
                        Err(PrivateError::Meter(why)) => {
                            failed(&why);
                            None
                        }
                        Err(why) => {
                            use vapor_proto::AccountReadiness::{Ready, SignedOut};
                            let next = if matches!(why, PrivateError::SignedOut) {
                                failed("Sign in to this Antigravity login again");
                                SignedOut
                            } else {
                                failed(AGY_UNVERIFIED);
                                unverified_agy()
                            };
                            let previous = vapor_core::lease::provider_readiness(&account);
                            if *previous != Ready
                                && !(*previous == unverified_agy() && next == SignedOut)
                            {
                                return None;
                            }
                            account.readiness = next;
                            account.usage = None;
                            return Some((idx, Observation::without_meter(account)));
                        }
                    }
                }
                ProviderKind::Antigravity => probe_antigravity_usage(Command::new(&bin), now_secs)
                    .await
                    .map_err(|why| failed(&why))
                    .ok()
                    .map(|(usage, identity, anonymous)| {
                        anonymous_agy = anonymous;
                        (usage, identity)
                    }),
            };
            // A cached meter is never evidence for spending a reset credit.
            let native = observed.is_some();
            // The file may not say when its numbers were read. Those stand in only for a
            // harness that has no others and no limit in force.
            let undated = (!local_claude
                && account.usage.is_none()
                && vapor_core::lease::account_quota_deadline(&account, now_secs).is_none())
            .then_some(now_secs);
            let result = observed.or_else(|| {
                let cached = extract_capacity_usage(fallback?, &account, undated)?;
                if cached.observed_at_secs > now_secs {
                    return None;
                }
                // It names no payer either. It cannot refill a cleared slot or replace a
                // newer reading.
                match &account.usage {
                    Some(last) => cached.observed_at_secs > last.observed_at_secs,
                    None => !local_claude,
                }
                .then_some((cached, None))
            });
            let Some((mut usage, identity)) = result else {
                account.usage = None;
                return readiness_changed.then_some((idx, Observation::without_meter(account)));
            };
            if let Some(seat) = &identity {
                subscription = Some(stamp_for(&seat.key, seat.plan.as_deref()));
            }
            // Only a single native reading can authorize spending. A mix of
            // readings can keep a limit in effect, but cannot certify a reset.
            let carried = same_payer
                && account.usage.as_ref().is_some_and(|previous| {
                    if native && (last_plan.is_none() || last_plan == subscription) {
                        hold_use(previous, &mut usage);
                    }
                    retain_claude_limits(previous, &mut usage, now_secs, native)
                });
            if carried {
                summary_windows = None;
            }
            let native = native && !carried;
            let renewed =
                native && allows_usage && session_window_renewed(&account, &usage, now_secs);
            account.usage = Some(usage);
            Some((
                idx,
                Observation {
                    account,
                    catalog,
                    model_usage,
                    identity: identity.filter(|_| !carried),
                    anonymous_agy: native && anonymous_agy,
                    // A carried limit can have the old meter's clock. This reading goes
                    // on with a series of its plan. A new plan waits for a whole reading.
                    subscription: subscription
                        .filter(|plan| !carried || last_plan.as_ref() == Some(plan)),
                    codex_plan,
                    native,
                    renewed,
                    login,
                    summary_windows,
                    codex_included,
                    // A cached reading can be for anyone.
                    payer: signed_in.filter(|_| native || carried),
                    banked,
                },
            ))
        });
    }
    let mut observations = Vec::new();
    while let Some(job) = jobs.join_next().await {
        if let Ok(Some(item)) = job {
            observations.push(item);
        }
    }
    observations.sort_by_key(|(idx, ..)| *idx);
    Pass {
        observations: observations
            .into_iter()
            .map(|(_, reading)| reading)
            .collect(),
        logins: std::mem::take(&mut *logins.lock().unwrap_or_else(|e| e.into_inner())),
        trouble: std::mem::take(&mut *trouble.lock().unwrap_or_else(|e| e.into_inner())),
    }
}

const NOT_SAID: &str = "Claude Code didn't say who is signed in";
const TOO_LONG: &str = "Claude Code took too long to answer";
/// A panic can repeat what the client printed, so that stays out too.
const UNREADABLE: &str = "Vapor couldn't read the answer";

/// The limits of the login in `folder`: what Claude Code wrote down by itself while that is
/// recent, or else its answer, if that comes before `until`. `status` says who is signed in.
async fn read_claude(
    bin: &str,
    folder: &Path,
    account: &AccountRecord,
    status: &Value,
    now_secs: u64,
    until: Instant,
    direct: bool,
) -> Result<ClaudeUsageReport, String> {
    // A cached meter can predate a hold or the request to read again.
    // Require a successful answer from this profile in either case.
    if direct || vapor_providers::interrupted::account_held(account) {
        let answer = probe_claude_usage_native(bin, account.config_dir.as_deref(), now_secs);
        return timeout_at(until, answer)
            .await
            .map_err(|_| TOO_LONG.to_owned())?;
    }
    let wrote = || claude_wrote(folder, account, status, now_secs);
    if let Some(report) = wrote().await {
        return Ok(report);
    }
    let answer = probe_claude_usage_native(bin, account.config_dir.as_deref(), now_secs);
    match timeout_at(until, answer).await {
        Ok(Ok(report)) => Ok(report),
        // The client writes its answer down before it searches the conversations, so a new
        // one can be there although it ran out of time.
        Ok(Err(why)) => wrote().await.ok_or(why),
        Err(_) => wrote().await.ok_or_else(|| TOO_LONG.to_owned()),
    }
}

/// What Claude Code wrote down, if that is for the account in `status` and at least as new as
/// what Vapor knows.
async fn claude_wrote(
    folder: &Path,
    account: &AccountRecord,
    status: &Value,
    now_secs: u64,
) -> Option<ClaudeUsageReport> {
    use vapor_providers::{claude_auth::settings_file, claude_usage::written};
    let known = account.usage.as_ref().map_or(0, |u| u.observed_at_secs);
    let folder = folder.to_owned();
    let read = move || written(&settings_file(&folder), now_secs);
    let written = crate::blocking::run(read).await.ok()??;
    (written.is_for(status) && written.report.snapshot.observed_at_secs >= known)
        .then_some(written.report)
}

pub(crate) fn resolve_agy_bin() -> String {
    vapor_providers::program(ProviderKind::Antigravity)
}

pub(crate) fn resolve_codex_bin() -> String {
    vapor_providers::program(ProviderKind::Codex)
}

/// The use of a limit falls only when the limit starts over, and then by a lot. Claude Code's
/// files round differently, and its sessions finish out of order, so a small fall is no news.
/// With the lower number, the next rise would count the same use again.
fn hold_use(previous: &UsageSnapshot, next: &mut UsageSnapshot) {
    let hold = |old: Option<&QuotaWindow>, new: &mut Option<QuotaWindow>| {
        let (Some(old), Some(new)) = (old, new.as_mut()) else {
            return;
        };
        let same = old
            .resets_at_secs
            .zip(new.resets_at_secs)
            .is_some_and(|(a, b)| a.abs_diff(b) <= RESET_JITTER_SECS);
        // A full limit that has room again is news.
        if same && old.used < BasisPoints::FULL && meter_change(old, new) == MeterChange::SmallDrop
        {
            new.used = old.used;
        }
    };
    hold(previous.five_hour.as_ref(), &mut next.five_hour);
    hold(previous.weekly.as_ref(), &mut next.weekly);
    for group in &mut next.groups {
        if let Some(old) = previous.groups.iter().find(|old| old.name == group.name) {
            hold(old.five_hour.as_ref(), &mut group.five_hour);
            hold(old.weekly.as_ref(), &mut group.weekly);
        }
    }
}

// A partial probe can report a new limit lasting beyond the one it
// omitted. Keep both, including when the partial reading came from disk.
fn retain_claude_limits(
    previous: &UsageSnapshot,
    next: &mut UsageSnapshot,
    now: u64,
    native: bool,
) -> bool {
    use vapor_core::ranking::window_limit_until;

    let mut carried = false;
    let mut undated_at = None;
    for (old, new) in [
        (&previous.five_hour, &mut next.five_hour),
        (&previous.weekly, &mut next.weekly),
    ] {
        // Only an explicit native bar can shorten a limit. A cache can
        // reveal a longer one even when it omits the other window.
        let mut at = next.observed_at_secs;
        if let Some(window) = old
            && let Some(until) = window_limit_until(window, previous.observed_at_secs, now)
            && new
                .as_ref()
                .is_none_or(|bar| !native && window_limit_until(bar, at, now) < Some(until))
        {
            *new = Some(window.clone());
            at = previous.observed_at_secs;
            carried = true;
        }
        if let Some(bar) = new
            && bar.used == BasisPoints::FULL
            && bar.resets_at_secs.is_none()
        {
            undated_at = undated_at.max(Some(at));
        }
    }
    if carried {
        // The snapshot has one clock. Preserve the later fallback expiry
        // of undated limits. Dated limits have their own deadlines.
        next.observed_at_secs =
            undated_at.unwrap_or_else(|| previous.observed_at_secs.min(next.observed_at_secs));
    }
    carried
}

fn read_after_session_limit(current: &AccountRecord, meter: &UsageSnapshot, now_secs: u64) -> bool {
    match vapor_core::lease::session_limit_noted_at(current, now_secs) {
        Some(Some(noted)) => meter.observed_at_secs > noted,
        // Without the time of the limit, only a reading of this pass is surely newer.
        Some(None) => meter.observed_at_secs == now_secs,
        None => false,
    }
}

/// With no known shared cap, the first native reading after a refusal
/// decides who can work. Clearing the pause leaves the model meters intact.
/// A known full shared meter still needs the evidence in `session_window_renewed`.
pub(crate) fn claude_session_can_resume(
    current: &AccountRecord,
    fresh: &AccountRecord,
    now_secs: u64,
) -> bool {
    current.id == fresh.id
        && fresh.provider == ProviderKind::Claude
        && current.provider == fresh.provider
        && !vapor_core::ranking::account_limit(current, now_secs)
        && fresh.usage.as_ref().is_some_and(|meter| {
            read_after_session_limit(current, meter, now_secs)
                && vapor_providers::claude_usage::has_model_room(meter, now_secs)
        })
}

/// A generic refusal can still be narrowed to Claude and GPT by a later
/// native reading for the same login. An explicit third-party report never
/// starts the login cooldown in the first place.
pub(crate) fn antigravity_third_party_only_session_limit(
    current: &AccountRecord,
    fresh: &AccountRecord,
    now_secs: u64,
) -> bool {
    current.provider == ProviderKind::Antigravity
        && current.id == fresh.id
        && fresh
            .usage
            .as_ref()
            .is_some_and(|meter| read_after_session_limit(current, meter, now_secs))
        && vapor_providers::antigravity::only_third_party_limit(fresh, now_secs)
}

/// Which enrollment can ask the host for its meter. The status line
/// decides which registered login receives the answer.
pub(crate) fn antigravity_meter_owner<'a>(
    local: impl Iterator<Item = &'a AccountRecord>,
) -> Option<&'a AccountRecord> {
    let row = vapor_providers::antigravity::native_owner(local)?;
    (vapor_providers::import::is_local_antigravity_id(&row.id.0)
        || row.facets.contains_key(vapor_proto::EXCLUSIVE_SLOT_FACET))
    .then_some(row)
}

/// Antigravity does not identify the refused group in every session.
/// A native reading must cover both families, and every open window must
/// have started after the refusal. Room in the old windows is insufficient.
pub(crate) fn antigravity_windows_renewed(
    current: &AccountRecord,
    usage: &UsageSnapshot,
    now_secs: u64,
) -> bool {
    let Some(Some(noted)) = vapor_core::lease::session_limit_noted_at(current, now_secs) else {
        return false;
    };
    let Some(deadline) = vapor_core::ranking::lifts_at(&current.readiness) else {
        return false;
    };
    if vapor_core::ranking::operator_hold(&current.readiness) {
        return false;
    }
    let renewed = |window: &Option<QuotaWindow>, span: u64| {
        window.as_ref().is_some_and(|w| {
            w.used < BasisPoints::FULL
                && w.window_secs == span
                && w.resets_at_secs.is_some_and(|reset| {
                    reset > now_secs
                        && reset <= now_secs.saturating_add(span)
                        && reset.abs_diff(deadline) > RESET_JITTER_SECS
                        && reset.saturating_sub(span) > noted.saturating_add(RESET_JITTER_SECS)
                })
        })
    };
    usage.observed_at_secs == now_secs
        && usage.groups.len() == 2
        && ["gemini", "3p"].iter().all(|name| {
            usage.groups.iter().any(|g| {
                g.name == *name
                    && renewed(&g.five_hour, FIVE_HOUR_WINDOW_SECS)
                    && renewed(&g.weekly, WEEKLY_WINDOW_SECS)
            })
        })
}

fn session_window_renewed(current: &AccountRecord, fresh: &UsageSnapshot, now_secs: u64) -> bool {
    read_after_session_limit(current, fresh, now_secs)
        && current
            .usage
            .as_ref()
            .is_some_and(|previous| session_renewed(current.provider, previous, fresh, now_secs))
}

pub(crate) async fn probe_claude_usage_native(
    claude_bin: &str,
    config_dir: Option<&str>,
    now_secs: u64,
) -> Result<ClaudeUsageReport, String> {
    let bin = claude_bin.to_string();
    let cfg = config_dir.map(PathBuf::from);
    crate::blocking::run(move || {
        probe_claude_usage_sync(&bin, cfg.as_deref(), now_secs, NATIVE_PROBE_TIMEOUT)
    })
    .await
    .map_err(|_| UNREADABLE.to_owned())?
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
            .map_err(|why| no_reading(&why).to_owned())
    })
    .await
    .map_err(|_| UNREADABLE.to_owned())?
}

const AGY_UNVERIFIED: &str = "Vapor couldn't verify the private Antigravity login";

pub(crate) fn unverified_agy() -> vapor_proto::AccountReadiness {
    vapor_proto::AccountReadiness::Limited {
        reason: AGY_UNVERIFIED.into(),
        resets_at_secs: None,
    }
}

enum PrivateError {
    SignedOut,
    Unverified,
    Meter(String),
}

/// A different person can sign in while Antigravity reads the limits.
/// Keep the meter only if the address matches on both sides of the call.
async fn probe_private_agy(
    home: &Path,
    bin: &str,
    row: &AccountRecord,
    now_secs: u64,
) -> Result<(UsageSnapshot, Option<Identity>), PrivateError> {
    let verified = async || {
        let (home, bin, row) = (home.to_owned(), bin.to_owned(), row.clone());
        crate::blocking::run(move || {
            vapor_providers::agy_profile::verified_command_in(
                &home,
                &row,
                &bin,
                NATIVE_PROBE_TIMEOUT,
            )
        })
        .await
        .map_err(|_| PrivateError::Unverified)?
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::PermissionDenied => PrivateError::SignedOut,
            _ => PrivateError::Unverified,
        })
    };
    let command = verified().await?;
    let answer = probe_antigravity_usage(command.into(), now_secs).await;
    verified().await?;
    answer
        .map(|(usage, identity, _)| (usage, identity))
        .map_err(PrivateError::Meter)
}

async fn probe_antigravity_usage(
    mut cmd: Command,
    now_secs: u64,
) -> Result<(UsageSnapshot, Option<Identity>, bool), String> {
    cmd.envs(vapor_providers::proxy::client()?)
        .args(["usage", "--json"])
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(NATIVE_PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            let limit = NATIVE_PROBE_TIMEOUT.as_secs();
            format!("Antigravity took more than {limit} seconds")
        })?
        .map_err(|e| format!("Antigravity didn't start: {e}"))?;
    if !output.status.success() {
        return Err(format!("Antigravity stopped with {}", output.status));
    }

    let stdout = std::str::from_utf8(&output.stdout).map_err(|_| "Antigravity showed no limits")?;
    let (usage, report) = parse_agy_usage_report(stdout.trim(), now_secs)
        .map_err(|_| "Antigravity showed no limits")?;
    Ok((
        usage,
        crate::trail::agy_identity(&report),
        crate::agy_login::anonymous_usage(&report),
    ))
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
    use vapor_proto::{AccountId, AccountReadiness, HostId};

    #[tokio::test]
    #[ignore = "after the timed run: runs the Grok command fixture (scripts/long-tests.sh)"]
    async fn grok_verifies_the_same_login_before_and_after_each_meter() {
        use std::fs;
        use vapor_providers::{grok, import};
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        let bin = dir.join("grok");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
set -eu
test "$CURSOR_CONFIG_DIR" = "$GROK_HOME/.cursor"
test -z "${XAI_API_KEY-}${GROK_API_KEY-}${CURSOR_API_KEY-}"
cd "$GROK_HOME"
case "$*" in
  --version) echo 'grok 2.0.31 (test) [unified]' ;;
  'whoami --format json') cat who ;;
  '--model grok-5-beta usage --json'|'--model grok-4.7 usage --json') echo "$2" > read-model; cat usage ;;
  models)
    test ! -f after || cp after who
    cat models ;;
  *) exit 1 ;;
esac
"#,
            0o700,
        );
        let write = |name: &str, body: &str| fs::write(dir.join(name), body).unwrap();
        let person = r#"{"isAuthenticated":true,"status":"authenticated","email":"dev@example.org","teamId":17}"#;
        let meter = r#"{"status":"ok","plan":"Pro","period":"monthly","usedPercent":42.5,"resetsAt":"2026-06-08T00:00:00Z","payAsYouGo":{"mode":"disabled"},"partialFailure":null}"#;
        let listed = "Available models:\n  * grok-5-beta (default)\n";
        write("who", person);
        write("usage", meter);
        write("models", listed);
        let who = grok::whoami(&bin, dir, LOGIN_WITHIN).unwrap().unwrap();
        let row = import::signed_in(ProviderKind::Grok, Some(dir), &who.email, Some(&who.key));
        let programs = || {
            Programs::installed()
                .with(ProviderKind::Grok, bin.to_str().unwrap())
                .with(ProviderKind::Codex, bin.to_str().unwrap())
        };
        let bins = programs();
        let read = async |account: AccountRecord| {
            let mut pass = probe_observations(
                std::slice::from_ref(&account),
                dir,
                1_780_272_000,
                &bins,
                ProbeScope::default(),
            )
            .await;
            pass.observations.pop().unwrap()
        };
        // [prompt.models] A fresh Home must get the model with the first
        // meter, before the next scheduled model refresh.
        let state =
            crate::DaemonState::new(Default::default(), None, None).with_home_dir(dir.to_owned());
        state.upsert_account(row.clone()).await.unwrap();
        let offer =
            || vapor_providers::model_cache::offer(dir, &row.id, vapor_proto::home::Family::Grok);
        assert!(offer().is_none());
        write("usage", &meter.replace("2026-06-08", "2099-06-08"));
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert_eq!(offer().unwrap().release, "grok-5-beta");
        let four = "Available models:\n  * grok-4.7 (default)\n  - grok-4.6\n  - grok-4.5\n";
        write("models", four);
        state.probe_with_programs(dir, &bins).await.unwrap();
        let old = offer().expect("a login without the beta can use Grok 4.7");
        assert_eq!(old.release, "grok-4.7");
        assert_eq!(
            fs::read_to_string(dir.join("read-model")).unwrap().trim(),
            old.release
        );
        assert!(old.efforts.contains(&vapor_proto::home::Effort::Xhigh));
        write("models", &format!("{four}  - grok-5-beta\n"));
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert_eq!(offer().unwrap().release, "grok-5-beta");
        assert_eq!(
            fs::read_to_string(dir.join("read-model")).unwrap().trim(),
            "grok-5-beta"
        );
        write("models", listed);
        let local = state.local_snapshot().await;
        assert_eq!(local.accounts[0].login_email(), Some("dev@example.org"));
        assert_eq!(local.accounts[0].login_plan(), Some("Pro"));
        assert!(state.snapshot().await.accounts[0].login_plan().is_none());
        // [missions.reserve] A monthly allowance can support a requested
        // session. Only a verified week counts toward extra work.
        let extra = |account: &AccountRecord| state.usage_notes().mission_meter(account);
        assert_eq!(extra(&local.accounts[0]), None);
        let tomorrow = vapor_os::time::rfc3339(vapor_os::time::now_secs() + 86_400);
        let weekly = meter
            .replace("monthly", "weekly")
            .replace("2026-06-08T00:00:00Z", &tomorrow);
        write("usage", &weekly);
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert_eq!(
            extra(&state.local_snapshot().await.accounts[0]),
            Some(vapor_core::missions::scaling::Windows::WeeklyOnly)
        );
        write(
            "models",
            "Available models:
  - grok-5-beta-other
",
        );
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert!(offer().is_none(), "a lost beta cannot keep its old offer");
        assert_eq!(extra(&state.local_snapshot().await.accounts[0]), None);
        write("models", listed);
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert!(offer().is_some());
        write("usage", &weekly.replace("disabled", "unlimited"));
        state.probe_with_programs(dir, &bins).await.unwrap();
        assert!(offer().is_none());
        let denied = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(denied.login_email(), Some("dev@example.org"));
        assert!(denied.usage.is_some());
        assert_eq!(extra(&denied), None);
        assert!(
            matches!(denied.readiness, AccountReadiness::Limited { reason, .. } if reason.contains("pay-as-you-go"))
        );
        // [usage.actions] Read again clears the old hold and publishes the
        // offer on the same pass. Raising the total cap removes it again.
        let capped = |limit| {
            weekly.replace(
                r#""disabled""#,
                &format!(r#""limited","usedCents":0,"limitCents":{limit}"#),
            )
        };
        write("models", four);
        write("usage", &capped(100));
        let refresh = async || {
            state
                .refresh_usage(ProviderKind::Grok, programs())
                .await
                .unwrap()
                .remove(0)
        };
        // A pause can end on the very pass that checks the new cap.
        // Reading a second time shouldn't be necessary.
        state
            .ledger()
            .write()
            .await
            .set_account_readiness(
                &row.id,
                vapor_core::ranking::hold_readiness("pause".into(), Some(1)),
            )
            .unwrap();
        let accepted = refresh().await;
        assert!(
            accepted.account.usage.is_some(),
            "the first read after a pause"
        );
        assert_eq!(accepted.details.unwrap().model, "grok-4.7");
        assert_eq!(
            accepted
                .account
                .usage
                .as_ref()
                .unwrap()
                .weekly
                .as_ref()
                .unwrap()
                .used,
            BasisPoints(4250)
        );
        assert!(grok::binding(&accepted.account).is_none());
        let restored = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(restored.readiness, AccountReadiness::Ready);
        assert_eq!(offer().unwrap().release, "grok-4.7");
        assert!(!state.usage_trouble().all().contains_key(&row.id));
        write("usage", &capped(101));
        let refused = refresh().await;
        assert!(refused.account.usage.is_some());
        assert!(matches!(
            refused.account.readiness,
            AccountReadiness::Limited { .. }
        ));
        assert!(offer().is_none());
        assert!(state.usage_trouble().all().contains_key(&row.id));
        write("usage", "{");
        let failed = refresh().await;
        assert!(failed.account.usage.is_none());
        assert!(failed.details.is_none());
        write("models", listed);
        // A restored Grok subscription never enters the comparison of Codex seats.
        for name in ["a", "b"] {
            state
                .upsert_account(codex_account(&dir.join(name), name))
                .await
                .unwrap();
        }
        write("usage", &meter.replace("2026-06-08", "2099-06-08"));
        state.probe_with_programs(dir, &bins).await.unwrap();
        let accounts = state.local_snapshot().await.accounts;
        assert_eq!(
            accounts.iter().find(|a| a.id == row.id).unwrap().readiness,
            AccountReadiness::Ready
        );

        write("usage", meter);
        let current = read(row.clone()).await;
        assert_eq!(current.identity.unwrap().key, who.key);
        let fresh = current.account;
        assert_eq!(
            fresh.usage.as_ref().unwrap().weekly.as_ref().unwrap().used,
            BasisPoints(4250)
        );
        write("models", "Available models:\n  - grok-5-beta-other\n");
        let denied = read(fresh.clone()).await.account;
        assert!(
            matches!(&denied.readiness,AccountReadiness::Limited {reason,..} if reason == grok::UNLISTED)
        );
        write("models", listed);
        assert_eq!(
            read(denied).await.account.readiness,
            AccountReadiness::Ready
        );
        write("usage", &meter.replace("disabled", "unlimited"));
        let blocked = read(fresh.clone()).await.account;
        assert_eq!(
            blocked.usage.unwrap().weekly.unwrap().used,
            BasisPoints(4250)
        );
        assert!(matches!(
            blocked.readiness,
            AccountReadiness::Limited { .. }
        ));
        write("usage", meter);
        write("after", &person.replace("17", "18"));
        let changed = read(fresh.clone()).await;
        assert!(changed.identity.is_none());
        assert!(changed.account.usage.is_none());
        assert_eq!(changed.account.readiness, AccountReadiness::SignedOut);
        write(
            "who",
            r#"{"status":"unauthenticated","isAuthenticated":false}"#,
        );
        assert_eq!(
            read(fresh.clone()).await.account.readiness,
            AccountReadiness::SignedOut
        );
        write("who", "{");
        assert!(matches!(
            read(fresh).await.account.readiness,
            AccountReadiness::Limited { .. }
        ));
    }

    fn unique_temp_dir(label: &str) -> crate::TempDir {
        crate::TempDir::new(&format!("vapor-probe-test-{label}"))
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

    // [usage.actions]
    #[test]
    fn a_failed_refresh_survives_a_cached_meter_but_never_impersonates_a_limit() {
        use vapor_providers::grok;
        let host = HostId("test-installation".into());
        let trouble = Trouble::default();
        for provider in ProviderKind::ALL {
            let mut row = sample_account("login", "Login", provider);
            let failed = |row: &AccountRecord| trouble.refresh_failures(&host)(row);
            assert!(!failed(&row));
            trouble.note([(row.id.clone(), "failed".into())].into(), None);
            assert!(failed(&row));
            row.usage = Some(UsageSnapshot::default());
            assert!(failed(&row));
            row.host_id = Some(HostId("fixture-remote".into()));
            assert!(!failed(&row));
            row.host_id = None;
            for readiness in [
                AccountReadiness::SignedOut,
                AccountReadiness::Held {
                    reason: "paused".into(),
                },
                vapor_providers::onboarding::signed_out_of_codex(),
                AccountReadiness::Limited {
                    reason: grok::UNVERIFIED.into(),
                    resets_at_secs: Some(100),
                },
            ] {
                row.readiness = readiness;
                assert!(!failed(&row));
            }
            row.usage = None;
            row.readiness = AccountReadiness::Limited {
                reason: grok::UNVERIFIED.into(),
                resets_at_secs: None,
            };
            assert!(!failed(&row));
            trouble.note([(row.id.clone(), grok::UNVERIFIED.into())].into(), None);
            assert_eq!(failed(&row), provider == ProviderKind::Grok);
            row.readiness = AccountReadiness::Limited {
                reason: grok::PAYGO.into(),
                resets_at_secs: None,
            };
            trouble.note([(row.id.clone(), grok::PAYGO.into())].into(), None);
            assert!(!failed(&row));
            trouble.note(BTreeMap::new(), None);
            row.readiness = AccountReadiness::Ready;
            assert!(!failed(&row));
        }
    }

    // Pin the test fixture's CODEX_HOME to the temporary home directory.
    fn codex_account(home: &Path, name: &str) -> AccountRecord {
        AccountRecord {
            config_dir: Some(home.join(".codex").to_string_lossy().into_owned()),
            ..sample_account(&format!("codex:{name}"), name, ProviderKind::Codex)
        }
    }

    // [usage.actions]
    #[test]
    fn private_agy_meter_stays_with_its_login_even_when_the_shared_login_changes() {
        use crate::agy_login::{CachedLogin, Check, assign_meter};
        use vapor_proto::{AGY_PROFILE, EXCLUSIVE_SLOT_FACET};
        let mut shared = sample_account("agy:shared", "shared", ProviderKind::Antigravity);
        shared.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({
                "state": "active", "email": "shared@example.org"
            }),
        );
        let mut private = sample_account("agy:private", "private", ProviderKind::Antigravity);
        private.config_dir = Some("/example/private/.gemini/antigravity-cli".into());
        private.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({
                "email": "private@example.org", "version": "1.6.7"
            }),
        );
        let mut ledger = vapor_core::PoolLedger::new();
        ledger.upsert_account(shared.clone());
        ledger.upsert_account(private.clone());
        let check = Check {
            generation: 0,
            previous: shared.id.clone(),
            owner: Some(shared.id.clone()),
            reading: CachedLogin::new(&shared, None, None),
        };
        let meter = |mut row: AccountRecord, at: u64| {
            row.usage = Some(UsageSnapshot {
                observed_at_secs: at,
                ..Default::default()
            });
            let mut reading = Observation::without_meter(row);
            reading.native = true;
            reading
        };
        for owner in [None, Some(&check)] {
            let mut readings = vec![meter(private.clone(), 20), meter(shared.clone(), 30)];
            assign_meter(owner, &ledger, &mut readings);
            let seen: Vec<_> = readings
                .iter()
                .map(|r| {
                    (
                        &r.account.id,
                        r.account.usage.as_ref().unwrap().observed_at_secs,
                    )
                })
                .collect();
            let mut expected = vec![(&private.id, 20)];
            if owner.is_some() {
                expected.push((&shared.id, 30));
            }
            assert_eq!(seen, expected);
        }
        let mut fallback = meter(private, 40);
        fallback.native = false;
        let mut readings = vec![fallback];
        assign_meter(Some(&check), &ledger, &mut readings);
        assert!(readings.is_empty());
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

    // Regression: after one failed native read, a file without a date reopened a harness
    // whose limit was in force until the next day.
    #[tokio::test]
    async fn a_cached_meter_cannot_replace_a_newer_reading_or_end_a_limit() {
        const NOW: u64 = 1_700_000_000;
        let home = unique_temp_dir("capacity-age");
        let config = home.join(".config/vapor");
        fs::create_dir_all(&config).unwrap();
        let used = |used: u16| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(NOW + 86_400),
            window_secs: WEEKLY_WINDOW_SECS,
        };
        let full = AccountRecord {
            usage: Some(UsageSnapshot {
                observed_at_secs: NOW - 180,
                five_hour: None,
                weekly: Some(used(10_000)),
                groups: vec![],
                earned_reset_available: false,
            }),
            ..codex_account(&home, "work")
        };
        let mut ledger = vapor_core::PoolLedger::new();
        let unread = codex_account(&home, "work");
        ledger.upsert_account(unread.clone());
        let limited = ledger
            .note_account_limit(&unread.id, NOW + 86_400, NOW - 10)
            .unwrap();
        for (account, checked, replaces) in [
            (&full, None, false),
            (&full, Some(NOW - 181), false),
            (&full, Some(NOW + 60), false),
            (&full, Some(NOW - 60), true),
            (&limited, None, false),
            (&unread, None, true),
        ] {
            let cache = serde_json::json!({
                "checkedAt": checked,
                "providers": {"codex": {"accounts": [
                    {"id": "work", "weekly": {"usedPercent": 20, "resetAt": NOW + 86_400}}
                ]}},
            });
            fs::write(config.join("usage.json"), cache.to_string()).unwrap();
            let accounts = [account.clone()];
            let updated =
                probe_local_usage_with_bins(&accounts, &home, NOW, "missing", "missing", "missing")
                    .await;
            let read = updated.first().map(|row| row.usage.clone().unwrap().weekly);
            assert_eq!(read, replaces.then(|| Some(used(2_000))), "{checked:?}");
        }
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
        vapor_test_support::write_ready_script(
            &script,
            "#!/bin/sh\necho '{\"buckets\":[{\"id\":\"gemini-weekly\",\"remaining_fraction\":0.5}]}'",
            0o755,
        );
        let mut accounts = [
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
        for states in [
            &["parked"][..],
            &["switching"],
            &["invalid"],
            &["active", "active"],
            &["active", "switching"],
            &["invalid", "active"],
            &["legacy", "parked"],
            &["legacy", "active"],
            &["active", "legacy"],
            &["parked", "active"],
        ] {
            for (row, state) in accounts.iter_mut().zip(states) {
                if *state == "legacy" {
                    row.facets.remove(vapor_proto::EXCLUSIVE_SLOT_FACET);
                    continue;
                }
                row.facets.insert(
                    vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
                    serde_json::json!({"state": state}),
                );
            }
            let observed = probe_local_usage_with_bins(
                &accounts[..states.len()],
                &home,
                7,
                script.to_str().unwrap(),
                "missing",
                "missing",
            )
            .await;
            let rows = &accounts[..states.len()];
            assert_eq!(
                antigravity_meter_owner(rows.iter()),
                antigravity_meter_owner(rows.iter().rev())
            );
            if matches!(
                states,
                ["parked" | "legacy", "active"] | ["active", "legacy"]
            ) {
                assert_eq!(observed.len(), 1);
                let active = states.iter().position(|s| *s == "active").unwrap();
                assert_eq!(observed[0].id, accounts[active].id);
            } else {
                assert!(observed.is_empty(), "{states:?}");
            }
        }
        fs::remove_dir_all(home).unwrap();
    }

    // Start the real probe code twice with a clean service environment.
    // A shell variable left in the test runner cannot help the second run.
    #[cfg(unix)]
    fn managed_probes(name: &str) -> Option<&'static str> {
        const CHILD: &str = "VAPOR_TEST_USAGE_ROUTE";
        match std::env::var(CHILD).as_deref() {
            Ok("direct") => return Some(r#"test -z "$HTTPS_PROXY$no_proxy" || exit 41"#),
            Ok("restart") => {
                return Some(
                    r#"test "$HTTPS_PROXY" = http://proxy.invalid:8123 && test "$no_proxy" = localhost,internal.invalid || exit 42"#,
                );
            }
            _ => {}
        }
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        for mode in ["direct", "restart"] {
            if mode == "restart" {
                let dir = home.join(".config/vapor");
                fs::create_dir_all(&dir).unwrap();
                use vapor_os::private_file::{Create, open};
                let file = open(&dir.join("managed-proxy.json"), Create::New).unwrap();
                serde_json::to_writer(file, &serde_json::json!({
                    "HTTPS_PROXY":"http://proxy.invalid:8123","no_proxy":"localhost,internal.invalid"
                })).unwrap();
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("HOME", home)
                .env("TMPDIR", home)
                .env("PATH", "/usr/bin:/bin")
                .env(CHILD, mode)
                .args(["--ignored", "--exact", &format!("probe::tests::{name}")])
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{mode} {out:?}"
            );
        }
        None
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts a mock agy script (scripts/long-tests.sh)"]
    async fn probes_antigravity_via_agy_usage_json() {
        let Some(route) = managed_probes("probes_antigravity_via_agy_usage_json") else {
            return;
        };
        let home = unique_temp_dir("agy-probe");
        let script = home.join("fake-agy");
        vapor_test_support::write_ready_script(
            &script,
            &r#"#!/bin/sh
if [ "$1" = "usage" ] && [ "$2" = "--json" ] && [ "$AGY_CLI_DISABLE_AUTO_UPDATE" = "true" ]; then
  printf '{"buckets":[{"id":"gemini-5h","remaining_fraction":0.75,"reset_time":1700005000},{"id":"gemini-weekly","remaining_fraction":0.5,"reset_time":1700500000}]}'
  exit 0
fi
exit 1
"#.replacen("#!/bin/sh", &format!("#!/bin/sh\n{route}"), 1),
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

        // A failed request or an empty success cannot lift a provider hold.
        // The global meter only speaks for the active login.
        let state = crate::state::DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.to_path_buf())
            .with_host_id(HostId("local".into()));
        let held = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Your account is blocked due to a Terms of Service violation.".into(),
        };
        for slot in ["active", "parked"] {
            let mut row = sample_account(
                &format!("antigravity:{slot}"),
                slot,
                ProviderKind::Antigravity,
            );
            row.facets.insert(
                vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
                serde_json::json!({"state":slot}),
            );
            row.readiness = held.clone();
            state.upsert_account(row).await.unwrap();
        }
        let empty = home.join("empty-agy");
        vapor_test_support::write_ready_script(
            &empty,
            "#!/bin/sh\necho '{\"buckets\":[]}'\n",
            0o755,
        );
        let failed = home.join("failed-agy");
        vapor_test_support::write_ready_script(
            &failed,
            r#"#!/bin/sh
echo '{"status":"ERROR","buckets":[{"id":"gemini-5h","remaining_fraction":0.75}]}'
"#,
            0o755,
        );
        for (bin, expected) in [
            ("missing-agy", held.clone()),
            (failed.to_str().unwrap(), held.clone()),
            (empty.to_str().unwrap(), held.clone()),
            (script.to_str().unwrap(), AccountReadiness::Ready),
        ] {
            let snap = state
                .probe_local_usage_with_home_and_bins(&home, bin, "missing", "missing")
                .await
                .unwrap();
            let active = snap
                .accounts
                .iter()
                .find(|a| a.id.0 == "antigravity:active")
                .unwrap();
            let parked = snap
                .accounts
                .iter()
                .find(|a| a.id.0 == "antigravity:parked")
                .unwrap();
            assert_eq!(active.readiness, expected);
            assert_eq!(parked.readiness, held);
        }

        let _ = fs::remove_dir_all(&home);
    }

    // [usage.actions]
    #[tokio::test]
    #[ignore = "after the timed run: queries a stand-in for Antigravity (scripts/long-tests.sh)"]
    async fn private_agy_meters_confirm_the_login_before_and_after_the_reading() {
        use crate::state::DaemonState;
        use vapor_proto::{AGY_PROFILE, EXCLUSIVE_SLOT_FACET};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.as_path();
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.to_owned())
            .with_host_id(HostId("test-installation".into()));
        let config = vapor_providers::agy_profile::create(home).unwrap();
        let profile = config.parent().unwrap().parent().unwrap();
        let mut private = sample_account("agy:private", "private", ProviderKind::Antigravity);
        private.host_id = Some(state.host_id().clone());
        private.pinned_host = private.host_id.clone();
        private.config_dir = Some(config.to_str().unwrap().into());
        private.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({
                "email": "private@example.org", "version": "1.6.7"
            }),
        );
        private.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"parked"}),
        );
        let mut shared = sample_account("agy:local", "shared", ProviderKind::Antigravity);
        {
            let mut pool = state.ledger().write().await;
            pool.upsert_account(private.clone());
            pool.upsert_account(shared.clone());
        }
        let script = home.join("agy");
        vapor_test_support::write_ready_script(
            &script,
            r#"#!/bin/sh
case "$*" in
  'usage --json')
    echo '{"buckets":[{"id":"gemini-5h","remaining_fraction":0.25}]}'
    exit 0 ;;
esac
case "$HOME" in "${0%/*}"/.config/vapor/profiles/agy/*) ;; *) exit 1 ;; esac
test "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1 || exit 1
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true || exit 1
test -f "$HOME/address" || exit 1
case "$*" in
  '--version') if test -e "$HOME/unsupported"; then echo unknown; else echo 1.6.7; fi ;;
  '--no-server login --status') echo "Signed in as $(cat "$HOME/address")" ;;
  '--no-server usage --json')
    echo usage >> "$HOME/calls"
    if test -e "$HOME/no-meter"; then exit 2; fi
    if test -e "$HOME/change"; then echo other@example.org > "$HOME/address"; fi
    echo '{"buckets":[{"id":"gemini-5h","remaining_fraction":0.75}]}' ;;
  *) exit 1 ;;
esac
"#,
            0o700,
        );
        let address = profile.join("address");
        let calls = profile.join("calls");
        fs::write(&address, "private@example.org").unwrap();
        let probe = async || {
            state
                .probe_local_usage_with_home_and_bins(
                    home,
                    script.to_str().unwrap(),
                    "missing",
                    "missing",
                )
                .await
                .unwrap();
            let ledger = state.ledger().read().await;
            let row = ledger.get_account(&private.id).unwrap();
            let used = row
                .usage
                .as_ref()
                .and_then(|u| u.five_hour.as_ref())
                .map(|w| w.used);
            (row.readiness.clone(), used)
        };
        let ready = (AccountReadiness::Ready, Some(BasisPoints(2_500)));
        assert_eq!(probe().await, ready);
        let global = state.account(&shared.id).await.unwrap();
        assert_eq!(
            global.usage.unwrap().five_hour.unwrap().used,
            BasisPoints(7_500)
        );

        // A switch of the shared slot doesn't stop the private meter. A sign-in
        // in the private folder while the meter runs invalidates its answer.
        shared.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"switching"}),
        );
        state.ledger().write().await.upsert_account(shared);
        fs::write(profile.join("unsupported"), "").unwrap();
        assert_eq!(probe().await, (unverified_agy(), ready.1));
        assert_eq!(fs::read_to_string(&calls).unwrap(), "usage\n");
        let warning = async || {
            let row = state.account(&private.id).await.unwrap();
            state.usage_trouble().refresh_failures(state.host_id())(&row)
        };
        assert!(warning().await);
        fs::remove_file(profile.join("unsupported")).unwrap();
        fs::write(profile.join("no-meter"), "").unwrap();
        assert_eq!(probe().await, (unverified_agy(), ready.1));
        assert!(warning().await);
        fs::remove_file(profile.join("no-meter")).unwrap();
        fs::write(profile.join("change"), "").unwrap();
        assert_eq!(probe().await, (AccountReadiness::SignedOut, None));
        assert!(!warning().await);
        fs::remove_file(profile.join("change")).unwrap();
        assert_eq!(probe().await, (AccountReadiness::SignedOut, None));
        assert_eq!(fs::read_to_string(&calls).unwrap(), "usage\n".repeat(3));
        fs::write(&address, "private@example.org").unwrap();
        assert_eq!(probe().await, ready);
        assert!(!warning().await);
        assert_eq!(fs::read_to_string(calls).unwrap(), "usage\n".repeat(4));
    }

    /// Waits for a fixture process to create `path`. It polls on a timer rather than
    /// spinning: a spin held a CPU the fixture needed on a four-CPU runner.
    #[cfg(unix)]
    async fn until_exists(path: &Path) {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    // A harness enrolled with no profile directory uses the client's default profile.
    #[tokio::test]
    #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
    async fn refresh_reads_the_sign_in_of_a_claude_harness_with_no_profile_directory() {
        use crate::state::DaemonState;
        use std::env;
        use vapor_proto::{AccountReadiness, HostId};

        const NAME: &str =
            "probe::tests::refresh_reads_the_sign_in_of_a_claude_harness_with_no_profile_directory";
        if env::var_os("VAPOR_CLAUDE_PROBE_FIXTURE").is_none() {
            let home = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(env::current_exe().unwrap())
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
        let bin = home.join("claude");
        // Like the client, the status command answers for the default profile when no
        // directory is named, and creates that profile as it does.
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
if [ "$*" = 'auth status --json' ]; then
    mkdir -p "$dir"
    if [ -f "$dir/status" ]; then cat "$dir/status"; else echo '{"loggedIn":false}'; fi
    if [ -f "$dir/after" ]; then mv "$dir/after" "$dir/status"; fi
elif [ -f "$dir/usage" ]; then
    cat "$dir/usage"
elif grep -q '"loggedIn":true' "$dir/status" 2>/dev/null; then
    printf '{"type":"result","subtype":"success","num_turns":0,"total_cost_usd":0,"result":"Current session: 42%% used (resets 4pm)\\nCurrent week (all models): 71%% used (resets Dec 10, 12pm)"}'
else
    exit 2
fi
"#,
            0o700,
        );
        let state = DaemonState::new(Default::default(), Some(home.join("pool.json")), None);
        let stale = UsageSnapshot {
            observed_at_secs: 1,
            five_hour: None,
            weekly: None,
            groups: Vec::new(),
            earned_reset_available: false,
        };
        let mut bare = sample_account("claude:bare", "Bare", ProviderKind::Claude);
        bare.usage = Some(stale.clone());
        let mut elsewhere = sample_account("claude:elsewhere", "Remote", ProviderKind::Claude);
        elsewhere.host_id = Some(HostId("fixture-remote".into()));
        elsewhere.usage = Some(stale);
        for row in [&bare, &elsewhere] {
            state.upsert_account(row.clone()).await.unwrap();
        }
        let probe = || async {
            state
                .probe_local_usage_with_home_and_bins(
                    &home,
                    "missing-agy",
                    bin.to_str().unwrap(),
                    "missing-codex",
                )
                .await
                .unwrap()
        };
        let row = |snap: &vapor_proto::PoolSnapshot, id: &AccountId| {
            snap.accounts.iter().find(|a| &a.id == id).unwrap().clone()
        };

        // Before the client has a default profile, no status command runs for the harness.
        let snap = probe().await;
        assert_eq!(row(&snap, &bare.id).readiness, AccountReadiness::Ready);
        assert!(
            !profile.exists(),
            "probing must not create the default profile"
        );

        fs::create_dir_all(&profile).unwrap();
        for (body, expected, metered) in [
            (r#"{"loggedIn":false}"#, AccountReadiness::SignedOut, false),
            // An answer that cannot be read cannot restore a signed-out harness.
            ("not a status", AccountReadiness::SignedOut, false),
            // Signing in is enough to run a session, but not to attribute a meter.
            (r#"{"loggedIn":true}"#, AccountReadiness::Ready, false),
            (
                r#"{"loggedIn":true,"orgId":"first"}"#,
                AccountReadiness::Ready,
                true,
            ),
            (r#"{"loggedIn":false}"#, AccountReadiness::SignedOut, false),
        ] {
            fs::write(profile.join("status"), body).unwrap();
            let snap = probe().await;
            let actual = row(&snap, &bare.id);
            assert_eq!(actual.readiness, expected, "{body}");
            assert_eq!(
                actual.usage.is_some(),
                metered,
                "only a named organization can supply a meter: {body}"
            );
            // A harness on another host is never judged by this machine's login.
            let remote = row(&snap, &elsewhere.id);
            assert_eq!(remote.readiness, AccountReadiness::Ready, "{body}");
            assert_eq!(remote.usage, elsewhere.usage, "{body}");
        }

        // What the client wrote down counts unless another account signs in meanwhile.
        let settings = serde_json::json!({
            "oauthAccount": {
                "accountUuid": "account",
                "organizationUuid": "first",
                "emailAddress": "you@example.com",
            },
            "cachedUsageUtilization": {
                "fetchedAtMs": (DaemonState::now_secs() - 60) * 1_000,
                "accountUuid": "account",
                "utilization": {
                    "five_hour": null,
                    "seven_day": {"utilization_precise": 0.0, "resets_at": null},
                    "limits": [],
                },
            },
        });
        fs::write(home.join(".claude.json"), settings.to_string()).unwrap();
        let status = |organization: &str| {
            serde_json::json!({"loggedIn": true, "orgId": organization, "email": "you@example.com"})
                .to_string()
        };
        fs::write(profile.join("status"), status("first")).unwrap();
        let known = row(&probe().await, &bare.id);
        assert_eq!(
            known.usage.as_ref().unwrap().weekly.as_ref().unwrap().used,
            BasisPoints::ZERO
        );
        // [usage.actions] The automatic pass can use that recent file.
        // An explicit read needs an answer to this request, even when
        // the saved and cached timestamps agree.
        let explicit = DaemonState::new(Default::default(), None, None);
        explicit.upsert_account(known.clone()).await.unwrap();
        let refresh = || async {
            let rows = explicit
                .refresh_usage(ProviderKind::Claude, Programs::installed())
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            rows.into_iter().next().unwrap().account.usage
        };
        fs::write(profile.join("usage"), "bad response").unwrap();
        assert!(refresh().await.is_none(), "returned a cached allowance");
        fs::remove_file(profile.join("usage")).unwrap();
        assert_eq!(
            refresh().await.unwrap().weekly.unwrap().used,
            BasisPoints(7100)
        );

        // An unnamed payer is no evidence of either a sign-out or an account change.
        let cache = home.join(".config/vapor");
        fs::create_dir_all(&cache).unwrap();
        let newer = serde_json::json!({
            "checkedAt": DaemonState::now_secs(),
            "claude": {"accounts": [{"id":"bare", "weekly":{"usedPercent": 37}}]}
        });
        fs::write(cache.join("usage.json"), newer.to_string()).unwrap();
        let unnamed = r#"{"loggedIn":true}"#;
        for (before, after) in [
            (unnamed.to_owned(), unnamed.to_owned()),
            (status("first"), status("  ")),
            (status("first"), unnamed.to_owned()),
        ] {
            fs::write(profile.join("status"), before).unwrap();
            fs::write(profile.join("after"), after).unwrap();
            let stale = row(&probe().await, &bare.id);
            assert_eq!(stale.readiness, AccountReadiness::Ready);
            assert_eq!(stale.usage, known.usage);
            assert!(state.usage_payers().known().contains_key(&bare.id));
        }
        fs::write(profile.join("status"), status("first")).unwrap();
        fs::write(profile.join("after"), status("second")).unwrap();
        assert!(row(&probe().await, &bare.id).usage.is_none());

        // The default profile can have a weekly allowance without a session meter.
        let now = DaemonState::now_secs();
        fs::write(
            profile.join("usage"),
            serde_json::json!({
                "type":"result","subtype":"success","num_turns":0,"total_cost_usd":0,
                "result":"Current week (all models): 54% used\nCurrent week (fable): 100% used"
            })
            .to_string(),
        )
        .unwrap();
        state
            .ledger()
            .write()
            .await
            .note_account_limit(&bare.id, now + 86_400, now - 1)
            .unwrap();
        let available = row(&probe().await, &bare.id);
        assert_eq!(available.readiness, AccountReadiness::Ready);
        let at = available.usage.as_ref().unwrap().observed_at_secs;
        assert!(vapor_providers::claude_usage::model_limit(
            &available,
            Some("fable"),
            at
        ));
        assert!(!vapor_providers::claude_usage::model_limit(
            &available,
            Some("opus"),
            at
        ));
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
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
mkdir -p "$dir"
if [ "$*" = 'auth status --json' ]; then
    if [ -p "$dir/release" ]; then : > "$dir/entered"; read -r _ < "$dir/release"; fi
    cat "$dir/status"
elif [ -f "$dir/next" ]; then
    cp "$dir/next" "$dir/status"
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
        custom.usage = Some(UsageSnapshot {
            observed_at_secs: 1,
            five_hour: None,
            weekly: None,
            groups: Vec::new(),
            earned_reset_available: false,
        });
        fs::create_dir_all(custom.config_dir.as_ref().unwrap()).unwrap();
        fs::write(home.join("custom/status"), r#"{"loggedIn":false}"#).unwrap();
        let mut missing = sample_account("claude:missing", "Missing", ProviderKind::Claude);
        let missing_dir = home.join("missing");
        missing.config_dir = Some(missing_dir.to_string_lossy().into_owned());
        for row in [&native, &elsewhere, &custom, &missing] {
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
            for row in [&native, &elsewhere, &custom, &missing] {
                let actual = snap.accounts.iter().find(|a| a.id == row.id).unwrap();
                let want = if row.id == native.id {
                    expected.clone()
                } else if row.id == custom.id {
                    AccountReadiness::SignedOut
                } else {
                    AccountReadiness::Ready
                };
                assert_eq!(actual.readiness, want, "{}", row.id.0);
                if row.id == custom.id {
                    assert!(
                        actual.usage.is_none(),
                        "signed-out custom profile must clear stale usage"
                    );
                }
                assert_eq!(actual.label, row.label);
            }
            assert!(
                !missing_dir.exists(),
                "probing must not create a missing custom config_dir"
            );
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
        // [limit.switch] A released login needs its own fresh reading before an
        // automatic switch can use it. No screen or second command asks for one.
        {
            // The preceding release can still be probing .claude. Its mock copies
            // next over status, so the two daemons need separate profile files.
            let profile = home.join(".config/vapor/profiles/claude/spare");
            fs::create_dir_all(&profile).unwrap();
            let spare = DaemonState::new(Default::default(), None, None);
            let mut login = native.clone();
            login.config_dir = Some(profile.to_str().unwrap().into());
            login.usage = custom.usage.clone();
            spare.upsert_account(login).await.unwrap();
            spare
                .hold_account(&native.id, "maintenance".into())
                .await
                .unwrap();
            fs::write(profile.join("status"), original).unwrap();
            fs::write(profile.join("next"), original).unwrap();
            let mut events = spare.subscribe();
            // The mock runs in blocking tasks, which hold the clock until they exit.
            tokio::time::pause();
            let released = spare.unhold_account(&native.id).await.unwrap().unwrap();
            assert_eq!(released.readiness, AccountReadiness::Ready);
            assert!(released.usage.is_none());
            assert!(spare.has_read_logins(), "no fresh reading requested");
            let reading = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let vapor_proto::PoolEvent::UsageObserved {
                        account_id, usage, ..
                    } = events.recv().await.unwrap()
                        && account_id == native.id
                    {
                        break usage;
                    }
                }
            })
            .await
            .expect("the login never got a new reading");
            tokio::time::resume();
            assert_eq!(reading.five_hour.as_ref().unwrap().used, BasisPoints(2_500));
            assert_eq!(
                spare.account(&native.id).await.unwrap().usage,
                Some(reading)
            );
        }
        // Auth status alone cannot lift a hold. The same profile must also
        // complete a fresh request without switching payer underneath it.
        let mut suspended = native.clone();
        suspended.readiness = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
        };
        state.upsert_account(suspended.clone()).await.unwrap();
        for (later, expected) in [
            (None, suspended.readiness.clone()),
            (Some(replacement), suspended.readiness.clone()),
            (Some(original), AccountReadiness::Ready),
        ] {
            fs::write(profile.join("status"), original).unwrap();
            if let Some(later) = later {
                fs::write(profile.join("next"), later).unwrap();
            }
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
        }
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

    /// The quota history and `harness.limit.reset` events a state holds.
    fn quota_resets(
        state: &crate::state::DaemonState,
    ) -> (vapor_proto::HarnessQuotaHistory, usize) {
        let db = state.vapor_store().unwrap();
        let logged = db
            .events_after("", 0, 500, &vapor_store::EventFilter::default())
            .unwrap()
            .events
            .iter()
            .filter(|e| e.event_type.as_str() == "harness.limit.reset")
            .count();
        (state.quota_history(None, 0).unwrap(), logged)
    }

    // A cached meter in usage.json carries no proof of when it was read: an undated
    // one gets the probe time, and a dated one names its own. Falls between cached
    // readings are never resets, so an older cache between two native readings
    // cannot invent one. Each reading here is dated later than the last.
    #[tokio::test]
    async fn a_fall_between_cached_readings_is_not_a_reset() {
        use crate::state::DaemonState;
        use vapor_core::RoutingPolicy;

        let home = unique_temp_dir("quota-history-cache");
        let vapor_cfg = home.join(".config/vapor");
        fs::create_dir_all(&vapor_cfg).unwrap();
        let now = DaemonState::now_secs();
        let due = now + 3 * 24 * 60 * 60;
        let write = |used: f64, checked: u64| {
            fs::write(
                vapor_cfg.join("usage.json"),
                format!(
                    r#"{{"checkedAt": {checked}, "providers": {{"codex": {{"accounts": [
                        {{ "id": "work", "weekly": {{ "usedPercent": {used}, "resetAt": {due} }} }}
                    ]}}}}}}"#
                ),
            )
            .unwrap();
        };
        let state = DaemonState::new(RoutingPolicy::default(), Some(home.join("pool.json")), None);
        state
            .upsert_account(codex_account(&home, "work"))
            .await
            .unwrap();
        for (used, age) in [(60.0, 400), (30.0, 300), (60.0, 200), (0.0, 100)] {
            write(used, now - age);
            state
                .probe_local_usage_with_home_and_bins(
                    &home,
                    "nonexistent-agy",
                    "nonexistent-claude",
                    "nonexistent-codex",
                )
                .await
                .unwrap();
        }
        let usage = state
            .account(&AccountId("codex:work".into()))
            .await
            .unwrap()
            .usage;
        assert_eq!(usage.unwrap().weekly.unwrap().used, BasisPoints::ZERO);
        let (history, logged) = quota_resets(&state);
        assert!(history.marks.is_empty(), "{history:?}");
        assert_eq!(logged, 0);

        let _ = fs::remove_dir_all(&home);
    }

    // An early reset between two native Codex readings lands in the quota history and
    // the event log once, timed by the probe; the first reading and a repeat add nothing.
    // Ignored, so only scripts/long-tests.sh runs it, on macOS: the mock is a shell script.
    #[tokio::test]
    #[ignore = "after the timed run: starts mock CLI and app-server scripts (scripts/long-tests.sh)"]
    async fn a_native_usage_drop_between_probes_is_kept_as_a_reset() {
        use crate::state::DaemonState;
        use vapor_core::RoutingPolicy;
        use vapor_proto::{QuotaMarkKind, QuotaWindowName};

        let home = unique_temp_dir("quota-history-native");
        fs::create_dir_all(home.join(".codex")).unwrap();
        let now = DaemonState::now_secs();
        let due = now + 3 * 24 * 60 * 60;
        let fake_codex = home.join("fake-codex");
        vapor_test_support::write_ready_script(
            &fake_codex,
            r#"#!/bin/sh
[ "$CODEX_HOME" = "${0%/*}/.codex" ] || exit 1
weekly=$(cat "${0%/*}/weekly")
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":1,"result":{"userAgent":"mock-codex"}}\n'
      ;;
    *'"id":2'*|*'"id":4'*)
      id=2; case "$line" in *'"id":4'*) id=4;; esac
      printf '{"id":%s,"result":{"account":{"type":"chatgpt","accountId":"acct-1","email":"u@example.com"}}}\n' "$id"
      ;;
    *'"id":3'*)
      printf '{"id":3,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"secondary":%s}}}\n' "$weekly"
      ;;
  esac
done
"#,
            0o755,
        );
        let weekly = |used: f64, reset_at: u64| {
            fs::write(
                home.join("weekly"),
                format!(
                    r#"{{"usedPercent":{used},"resetsAt":{reset_at},"windowDurationMins":10080}}"#
                ),
            )
            .unwrap();
        };
        let state = DaemonState::new(RoutingPolicy::default(), Some(home.join("pool.json")), None);
        state
            .upsert_account(codex_account(&home, "work"))
            .await
            .unwrap();
        let probe = || {
            state.probe_local_usage_with_home_and_bins(
                &home,
                "nonexistent-agy",
                "nonexistent-claude",
                fake_codex.to_str().unwrap(),
            )
        };

        let meter = || async {
            let row = state
                .account(&AccountId("codex:work".into()))
                .await
                .unwrap();
            row.usage.and_then(|u| u.weekly).map(|w| w.used)
        };
        weekly(100.0, due);
        probe().await.unwrap();
        assert_eq!(meter().await, Some(BasisPoints::FULL));
        let (history, logged) = quota_resets(&state);
        assert!(history.marks.is_empty(), "{history:?}");
        assert_eq!(logged, 0);

        weekly(0.0, now + 7 * 24 * 60 * 60);
        probe().await.unwrap();
        assert_eq!(meter().await, Some(BasisPoints::ZERO));
        probe().await.unwrap();
        let (history, logged) = quota_resets(&state);
        assert_eq!(history.marks.len(), 1, "{history:?}");
        assert_eq!(logged, 1);
        let mark = &history.marks[0];
        assert_eq!(mark.account_id, AccountId("codex:work".into()));
        assert_eq!(mark.kind, QuotaMarkKind::Reset);
        assert_eq!(mark.window, Some(QuotaWindowName::Weekly));
        assert_eq!(mark.used_before, Some(BasisPoints::FULL));
        assert_eq!(mark.used_after, Some(BasisPoints::ZERO));
        assert_eq!(mark.scheduled_reset_at_secs, Some(due));
        assert!(mark.observed_at_secs >= now);
        assert!(
            mark.early_by_secs
                .is_some_and(|early| early > 2 * 24 * 60 * 60)
        );
        assert_eq!(history.summaries[0].early_resets, 1);

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts mock CLI and app-server scripts (scripts/long-tests.sh)"]
    async fn probes_native_claude_and_codex_with_json_fallback() {
        let Some(route) = managed_probes("probes_native_claude_and_codex_with_json_fallback")
        else {
            return;
        };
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
        vapor_test_support::write_ready_script(
            &fake_claude,
            &r#"#!/bin/sh
[ "$1" != auth ] || exec echo '{"loggedIn":true,"orgId":"fixture"}'
printf '{"type":"result","subtype":"success","num_turns":0,"total_cost_usd":0,"result":"Current session: 42%% used (resets 4pm)\\nCurrent week (all models): 71%% used (resets Dec 10, 12pm)\\nCurrent week (fable): 100%% used"}'
"#.replacen("#!/bin/sh", &format!("#!/bin/sh\n{route}"), 1),
            0o755,
        );

        let fake_codex = home.join("fake-codex");
        vapor_test_support::write_ready_script(
            &fake_codex,
            &r#"#!/bin/sh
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
"#.replacen("#!/bin/sh", &format!("#!/bin/sh\n{route}"), 1),
            0o755,
        );

        let mut signed_in = sample_account("claude:native-c", "native-c", ProviderKind::Claude);
        signed_in.config_dir = Some(home.to_str().unwrap().into());
        let accounts = vec![signed_in, codex_account(&home, "native-x")];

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
        vapor_test_support::write_ready_script(
            &slow_claude,
            r#"#!/bin/sh
[ "$1" != auth ] || exec echo '{"loggedIn":true,"orgId":"fixture"}'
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
                let name = format!("acct-{i}");
                let folder = home.join(&name);
                fs::create_dir(&folder).unwrap();
                let id = format!("claude:{name}");
                let mut row = sample_account(&id, &name, ProviderKind::Claude);
                row.config_dir = Some(folder.to_str().unwrap().into());
                row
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

    // Regression: harnesses set `Limited` by a session that hit one Claude model's limit
    // return to routing only on a native meter observed strictly after `limit_noted_at` that
    // shows both all-model allowances open and at least one named model still available.
    #[test]
    fn a_claude_session_limit_on_one_model_lifts_on_a_fresh_meter() {
        use vapor_core::lease::PoolLedger;
        use vapor_proto::QuotaGroup;
        let now = 1_797_264_777;
        let week = |used| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + 4 * 86_400),
            window_secs: 604_800,
        };
        let mut ledger = PoolLedger::new();
        let account = sample_account("claude:a", "a", ProviderKind::Claude);
        let id = account.id.clone();
        ledger.upsert_account(account);
        let current = ledger
            .note_account_limit(&id, now + 4 * 86_400, now - 10)
            .unwrap();

        let mut fresh = sample_account("claude:a", "a", ProviderKind::Claude);
        fresh.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(week(1_000)),
            weekly: Some(week(5_400)),
            groups: vec![QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(week(10_000)),
            }],
            earned_reset_available: false,
        });
        assert!(claude_session_can_resume(&current, &fresh, now));

        // Pre-limit and same-second meters (`observed_at_secs <= limit_noted_at`) never lift.
        for obs in [now - 11, now - 10] {
            fresh.usage.as_mut().unwrap().observed_at_secs = obs;
            assert!(!claude_session_can_resume(&current, &fresh, now));
        }
        fresh.usage.as_mut().unwrap().observed_at_secs = now;

        // A legacy `LIMIT_SEEN` without `limit_noted_at` still lifts on a fresh probe.
        let mut legacy = sample_account("claude:a", "a", ProviderKind::Claude);
        legacy.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 4 * 86_400),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        assert!(claude_session_can_resume(&legacy, &fresh, now));

        // The client can write its reading down after the limit and before this pass. Without
        // the time of the limit, only a reading of this pass is surely newer.
        let mut written = fresh.clone();
        written.usage.as_mut().unwrap().observed_at_secs = now - 5;
        let mut weekly = written.clone();
        weekly.usage.as_mut().unwrap().five_hour = None;
        for reading in [&written, &weekly] {
            for (row, lifts) in [(&current, true), (&legacy, false)] {
                assert_eq!(claude_session_can_resume(row, reading, now), lifts);
            }
        }

        // An operator hold, a timed hold without a session limit, a sign-out, or a
        // meter-reported limit is never lifted here.
        for mut other in [
            AccountReadiness::Held {
                reason: "hold".into(),
            },
            vapor_core::ranking::hold_readiness("maintenance".into(), Some(now + 600)),
            AccountReadiness::SignedOut,
            AccountReadiness::Limited {
                resets_at_secs: Some(now + 60),
                reason: vapor_core::ranking::METER_LIMIT.into(),
            },
        ] {
            let mut row = sample_account("claude:a", "a", ProviderKind::Claude);
            std::mem::swap(&mut row.readiness, &mut other);
            assert!(!claude_session_can_resume(&row, &fresh, now));
        }

        // A timed hold with an underlying `LIMIT_SEEN` qualifies so `confirm_account_quota_reset`
        // can clear the underlying quota cooldown while keeping the timed hold active.
        let held_id = AccountId("claude:held".into());
        ledger.upsert_account(sample_account("claude:held", "held", ProviderKind::Claude));
        ledger
            .set_account_readiness(
                &held_id,
                vapor_core::ranking::hold_readiness("maintenance".into(), Some(now + 600)),
            )
            .unwrap();
        let held_with_limit = ledger
            .note_account_limit(&held_id, now + 4 * 86_400, now - 10)
            .unwrap();
        assert!(!claude_session_can_resume(&held_with_limit, &fresh, now));
        let mut held_reading = held_with_limit.clone();
        held_reading.usage.clone_from(&fresh.usage);
        assert!(claude_session_can_resume(
            &held_with_limit,
            &held_reading,
            now
        ));

        // With the all-model weekly allowance used up, the whole harness waits.
        fresh.usage.as_mut().unwrap().weekly = Some(week(10_000));
        assert!(!claude_session_can_resume(&current, &fresh, now));
    }

    #[test]
    fn a_session_refusal_outlives_any_one_antigravity_meter() {
        let now = 1_797_264_777;
        let noted = now - 80_000;
        let mut ledger = vapor_core::lease::PoolLedger::new();
        let account = sample_account("antigravity:local", "local", ProviderKind::Antigravity);
        let id = account.id.clone();
        ledger.upsert_account(account);
        let current = ledger
            .note_account_limit(&id, now + 150_000, noted)
            .unwrap();
        let open = parse_agy_usage_json(
            &serde_json::json!({
                "buckets": [
                    {"id":"3p-5h","remaining_fraction":0.1,"reset_time":now + 300},
                    {"id":"3p-weekly","remaining_fraction":0.2,"reset_time":now + 580_000},
                    {"id":"gemini-5h","remaining_fraction":0.8,"reset_time":now + 3_000},
                    {"id":"gemini-weekly","remaining_fraction":0.4,"reset_time":now + 590_000},
                ]
            })
            .to_string(),
            now,
        )
        .unwrap();
        let renewed = |usage: &UsageSnapshot| antigravity_windows_renewed(&current, usage, now);
        assert!(renewed(&open));
        for family in 0..2 {
            let mut missing = open.clone();
            missing.groups.remove(family);
            assert!(!renewed(&missing));
            for short in [true, false] {
                let reject = |replacement| {
                    let mut sample = open.clone();
                    let g = &mut sample.groups[family];
                    if short {
                        g.five_hour = replacement;
                    } else {
                        g.weekly = replacement;
                    }
                    assert!(!renewed(&sample));
                };
                reject(None);
                let secs = if short {
                    FIVE_HOUR_WINDOW_SECS
                } else {
                    WEEKLY_WINDOW_SECS
                };
                let mut meter = QuotaWindow {
                    used: BasisPoints::FULL,
                    window_secs: secs,
                    resets_at_secs: Some(now + 100),
                };
                reject(Some(meter.clone()));
                meter.used = BasisPoints(100);
                for reset in [None, Some(now), Some(now + secs + 1), Some(noted + secs)] {
                    meter.resets_at_secs = reset;
                    reject(Some(meter.clone()));
                }
            }
        }
        let mut stale = open.clone();
        stale.observed_at_secs = noted;
        assert!(!renewed(&stale));
        let mut legacy = current.clone();
        legacy.facets.clear();
        assert!(!antigravity_windows_renewed(&legacy, &open, now));
        let mut held = current.clone();
        held.readiness = vapor_core::ranking::hold_readiness("manual".into(), Some(now + 600));
        assert!(!antigravity_windows_renewed(&held, &open, now));
        let mut unknown = open.clone();
        unknown.groups[0].name = "unknown".into();
        assert!(!renewed(&unknown));
        let mut bad_span = open.clone();
        bad_span.groups[1].weekly.as_mut().unwrap().window_secs = 0;
        assert!(!renewed(&bad_span));

        // Another session hit a limit in the replacement windows. A
        // reading with room in those windows cannot lift that refusal.
        let _ = ledger.note_account_limit(&id, now + 150_000, now - 10);
        assert!(!antigravity_windows_renewed(
            ledger.get_account(&id).unwrap(),
            &open,
            now
        ));
    }

    #[tokio::test]
    async fn an_antigravity_screen_report_and_a_new_meter_release_gemini_without_a_transcript() {
        use axum::{Extension, body::Body, http::Request};
        use tower::ServiceExt;
        use vapor_proto::{AcquireLeaseRequest, ModelTier, PoolEvent, SessionId};

        let home = unique_temp_dir("agy-report");
        let state = crate::state::DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.to_path_buf())
            .with_host_id(HostId("local".into()));
        let provider = ProviderKind::Antigravity;
        let login = sample_account("antigravity:local", "local", provider);
        let id = login.id.clone();
        state.upsert_account(login).await.unwrap();
        let session_id = SessionId("screen".into());
        let lease = state
            .acquire_lease(AcquireLeaseRequest {
                session_id: session_id.clone(),
                host_id: state.host_id().clone(),
                provider,
                tier: ModelTier::Standard,
                exclude_accounts: vec![],
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, id);

        let reports = crate::reports_v2::routes()
            .layer(Extension(crate::tokens::Writer::Wrapper {
                session: session_id.0.clone(),
            }))
            .with_state(state.clone());
        const THIRD_PARTY: &str = "Antigravity third-party usage limit reached";
        const GENERAL: &str = "Antigravity usage limit reached";
        let send_report = async |report_id: &str, reason: &str| {
            let event = PoolEvent::LimitHit {
                session_id: session_id.clone(),
                account_id: id.clone(),
                provider,
                reason: reason.into(),
                resolved_by_reset: false,
            };
            let body = serde_json::json!({
                "id": report_id, "type": "harness.limit.reached", "event": event
            });
            let request = Request::post("/events/reports")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = reports.clone().oneshot(request).await.unwrap();
            assert!(response.status().is_success());
        };
        // The screen names the group even before the first meter reading.
        let before = state.account(&id).await.unwrap();
        assert!(before.usage.is_none());
        send_report("third-party", THIRD_PARTY).await;
        assert_eq!(state.account(&id).await.unwrap(), before);
        let history = state.quota_history(Some(&id), 0).unwrap();
        assert_eq!(history.marks.len(), 1);
        assert_eq!(history.marks[0].group.as_deref(), Some("3p"));
        assert_eq!(history.marks[0].window, None);
        assert_eq!(history.marks[0].scheduled_reset_at_secs, None);

        send_report("refusal", GENERAL).await;
        let limited = state.account(&id).await.unwrap();
        send_report("another-third-party", THIRD_PARTY).await;
        assert_eq!(state.account(&id).await.unwrap(), limited);
        // Place the reading relative to the report, independent of how long the test takes.
        let noted = vapor_core::lease::session_limit_noted_at(&limited, 0)
            .flatten()
            .expect("the wrapper report must mark the login");
        let now = noted + 1;
        let mut fresh = limited.clone();
        fresh.usage = Some(
            parse_agy_usage_json(
                &serde_json::json!({"buckets": [
                    {"id": "gemini-5h", "remaining_fraction": 0.9, "reset_time": now + 3600},
                    {"id": "gemini-weekly", "remaining_fraction": 0.7, "reset_time": now + 86400},
                    {"id": "3p-5h", "remaining_fraction": 0.0, "reset_time": now + 4323}
                ]})
                .to_string(),
                now,
            )
            .unwrap(),
        );
        assert!(antigravity_third_party_only_session_limit(
            &limited, &fresh, now
        ));
        {
            let mut ledger = state.ledger().write().await;
            ledger.confirm_account_quota_reset(&id).unwrap();
            ledger
                .update_account_usage(&id, fresh.usage.unwrap())
                .unwrap();
            ledger.sync_meter_readiness(&id, now);
        }
        // A lost reply must not put Gemini back on hold after the next reading.
        send_report("refusal", GENERAL).await;
        send_report("third-party", THIRD_PARTY).await;
        assert_eq!(state.quota_history(Some(&id), 0).unwrap().marks.len(), 2);
        let ready = state.account(&id).await.unwrap();
        assert_eq!(ready.readiness, AccountReadiness::Ready);
        assert!(vapor_providers::antigravity::only_third_party_limit(
            &ready, now
        ));
        // A new report can name the full window, but cannot undo a person's hold.
        let held = state
            .hold_account_until(&id, "pause".into(), Some(now + 600))
            .await
            .unwrap()
            .unwrap();
        send_report("metered", THIRD_PARTY).await;
        assert_eq!(state.account(&id).await.unwrap(), held);
        let history = state.quota_history(Some(&id), 0).unwrap();
        assert_eq!(history.marks.len(), 3);
        let full = history
            .marks
            .iter()
            .find(|mark| mark.window.is_some())
            .unwrap();
        assert_eq!(full.group.as_deref(), Some("3p"));
        assert_eq!(full.window, Some(vapor_proto::QuotaWindowName::FiveHour));
        assert_eq!(full.scheduled_reset_at_secs, Some(now + 4323));
    }

    #[test]
    fn antigravity_third_party_only_session_limit_requires_post_limit_meter() {
        let now = 1_797_613_200_u64;
        let noted = now - 600;
        let mut ledger = vapor_core::PoolLedger::default();
        let account = sample_account("antigravity:local", "local", ProviderKind::Antigravity);
        let id = account.id.clone();
        ledger.upsert_account(account);
        let limited = ledger
            .note_account_limit(&id, now + 150_000, noted)
            .unwrap();

        let make_fresh = |observed: u64, third_party_weekly_rem: f64, gemini_5h_rem: f64| {
            let mut row = limited.clone();
            row.usage = Some(
                parse_agy_usage_json(
                    &serde_json::json!({
                        "buckets": [
                            {"id": "gemini-5h", "remaining_fraction": gemini_5h_rem, "reset_time": now + 3600},
                            {"id": "gemini-weekly", "remaining_fraction": 0.71, "reset_time": now + 6 * 86400},
                            {"id": "3p-5h", "disabled": true, "remaining_fraction": 1.0},
                            {"id": "3p-weekly", "remaining_fraction": third_party_weekly_rem, "reset_time": now + 6 * 86400}
                        ]
                    })
                    .to_string(),
                    observed,
                )
                .unwrap(),
            );
            row
        };

        // Pre-limit and same-second meters do not lift the session limit.
        assert!(!antigravity_third_party_only_session_limit(
            &limited,
            &make_fresh(noted - 1, 0.0, 0.92),
            now
        ));
        assert!(!antigravity_third_party_only_session_limit(
            &limited,
            &make_fresh(noted, 0.0, 0.92),
            now
        ));

        // Post-limit meter with only 3p full lifts it; both open or Gemini full do not.
        let post_limit = make_fresh(noted + 1, 0.0, 0.92);
        assert!(antigravity_third_party_only_session_limit(
            &limited,
            &post_limit,
            now
        ));
        let mut other = post_limit.clone();
        other.id = AccountId("antigravity:other".into());
        assert!(!antigravity_third_party_only_session_limit(
            &limited, &other, now
        ));
        let mut legacy = limited.clone();
        legacy.facets.clear();
        assert!(!antigravity_third_party_only_session_limit(
            &legacy,
            &post_limit,
            now
        ));
        assert!(antigravity_third_party_only_session_limit(
            &legacy,
            &make_fresh(now, 0.0, 0.92),
            now
        ));
        assert!(!antigravity_third_party_only_session_limit(
            &limited,
            &make_fresh(noted + 1, 0.25, 0.92),
            now
        ));
        assert!(!antigravity_third_party_only_session_limit(
            &limited,
            &make_fresh(noted + 1, 0.0, 0.0),
            now
        ));

        // Underneath an operator timed hold, the predicate still fires so
        // `confirm_account_quota_reset` clears the saved session limit while keeping the hold.
        let held = ledger
            .set_account_readiness(
                &id,
                vapor_core::ranking::hold_readiness("manual".into(), Some(now + 1800)),
            )
            .unwrap();
        assert!(antigravity_third_party_only_session_limit(
            &held,
            &post_limit,
            now
        ));
        let cleared = ledger.confirm_account_quota_reset(&id).unwrap();
        assert!(vapor_core::ranking::timed_hold(&cleared.readiness));
        assert_eq!(
            vapor_core::lease::session_limit_noted_at(&cleared, now),
            None
        );

        // No active session limit (ready or missing facet) returns false.
        let ready = sample_account("antigravity:local", "local", ProviderKind::Antigravity);
        assert!(!antigravity_third_party_only_session_limit(
            &ready,
            &post_limit,
            now
        ));
    }

    // [usage.login] A person can claim the reset before the next probe, or after
    // the daemon has already read the full meter.
    #[test]
    fn a_manual_reset_needs_a_drop_read_after_the_session_limit() {
        let now = 1_800_000_000;
        let noted = now - 30;
        let old = now + 3 * 86_400;
        let week = |at, used, reset| UsageSnapshot {
            observed_at_secs: at,
            weekly: Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(reset),
                window_secs: WEEKLY_WINDOW_SECS,
            }),
            ..Default::default()
        };
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            for (used, until) in [(9_900, noted + 3_600), (10_000, old)] {
                let mut ledger = vapor_core::lease::PoolLedger::new();
                let mut row = sample_account("a", "a", provider);
                let id = row.id.clone();
                row.usage = Some(week(noted - 60, used, old));
                ledger.upsert_account(row);
                let limited = ledger.note_account_limit(&id, until, noted).unwrap();
                let new = now + WEEKLY_WINDOW_SECS;
                for at in [noted - 1, noted] {
                    assert!(!session_window_renewed(&limited, &week(at, 800, new), now));
                }
                for reset in [old, old + RESET_JITTER_SECS, new] {
                    assert!(session_window_renewed(
                        &limited,
                        &week(now, used - 500, reset),
                        now
                    ));
                    assert!(!session_window_renewed(
                        &limited,
                        &week(now, used - 499, reset),
                        now
                    ));
                }
                let mut idle = week(now, 800, new);
                idle.five_hour = Some(QuotaWindow {
                    used: BasisPoints::ZERO,
                    window_secs: 5 * 3_600,
                    resets_at_secs: None,
                });
                assert!(session_window_renewed(&limited, &idle, now));
                idle.weekly.as_mut().unwrap().resets_at_secs = None;
                assert!(session_window_renewed(&limited, &idle, now));
                idle.weekly.as_mut().unwrap().used = BasisPoints::ZERO;
                assert!(session_window_renewed(&limited, &idle, now));
                let full = ledger
                    .update_account_usage(&id, week(noted + 1, 10_000, old))
                    .unwrap();
                assert!(session_window_renewed(&full, &week(now, 800, new), now));
            }
        }
    }

    /// A login whose session stopped at a limit after `before` was read.
    fn at_a_limit(provider: ProviderKind, before: UsageSnapshot, until: u64) -> AccountRecord {
        let noted = before.observed_at_secs + 30;
        let mut ledger = vapor_core::lease::PoolLedger::new();
        let mut row = sample_account("a", "a", provider);
        let id = row.id.clone();
        row.usage = Some(before);
        ledger.upsert_account(row);
        ledger.note_account_limit(&id, until, noted).unwrap()
    }

    fn five_hours(used: u16, resets: u64) -> Option<QuotaWindow> {
        Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: 5 * 3_600,
        })
    }

    fn week(used: u16, resets: u64) -> Option<QuotaWindow> {
        Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(resets),
            window_secs: WEEKLY_WINDOW_SECS,
        })
    }

    // [usage.login] After a real reset Claude says: "Limits reset. Your weekly limits start
    // fresh. Your week still resets Dec 28 at 7:00 PM." Only the use falls.
    #[test]
    fn a_reset_by_hand_ends_the_pause_although_the_week_keeps_its_end() {
        let now = 1_800_000_000;
        let monday = now + 5 * 86_400;
        for (used, until) in [(9_700, now + 3_000), (10_000, monday)] {
            let before = UsageSnapshot {
                observed_at_secs: now - 600,
                weekly: week(used, monday),
                ..Default::default()
            };
            let limited = at_a_limit(ProviderKind::Claude, before, until);
            let fresh = UsageSnapshot {
                observed_at_secs: now,
                weekly: week(0, monday),
                ..Default::default()
            };
            assert!(
                session_window_renewed(&limited, &fresh, now),
                "the week went from {used} to 0 and has room again"
            );
        }
    }

    // [usage.login] Somebody claims on the phone and goes on with the login on another machine,
    // while this one sleeps. Use never falls within a week, so room proves the reset.
    #[test]
    fn a_week_reset_elsewhere_counts_although_much_of_it_is_used_again() {
        let now = 1_800_000_000;
        let monday = now + 3 * 86_400;
        let read = |at, used| UsageSnapshot {
            observed_at_secs: at,
            weekly: week(used, monday),
            ..Default::default()
        };
        let limited = at_a_limit(ProviderKind::Claude, read(now - 80_000, 10_000), monday);
        assert!(!session_window_renewed(&limited, &read(now, 9_800), now));
        assert!(session_window_renewed(&limited, &read(now, 6_000), now));

        // The session may have used up the week since the last reading.
        let limited = at_a_limit(ProviderKind::Claude, read(now - 80_000, 400), monday);
        assert!(!session_window_renewed(&limited, &read(now, 200), now));
        assert!(session_window_renewed(&limited, &read(now, 0), now));
    }

    // [usage.login] A login that rested has an unused session window before and after. Codex
    // moves its reset time with every reading, and Claude names none. Neither says anything
    // about the week that ran out.
    #[test]
    fn an_unused_window_beside_the_full_week_is_no_reset() {
        let now = 1_800_000_000;
        let week_end = now + 3 * 86_400;
        for provider in [ProviderKind::Codex, ProviderKind::Claude] {
            let read = |at: u64| UsageSnapshot {
                observed_at_secs: at,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::ZERO,
                    window_secs: 5 * 3_600,
                    resets_at_secs: (provider == ProviderKind::Codex).then_some(at + 5 * 3_600),
                }),
                weekly: week(9_900, week_end),
                ..Default::default()
            };
            let limited = at_a_limit(provider, read(now - 600), now + 3_000);
            assert!(
                !session_window_renewed(&limited, &read(now), now),
                "{provider:?}"
            );
        }
    }

    // [usage.login] Five hours that ended on their own say nothing about a weekly refusal.
    #[test]
    fn an_expired_higher_meter_cannot_decide_whether_the_week_reset() {
        let now = 1_800_000_000;
        let end = now + 3 * 86_400;
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let before = UsageSnapshot {
                observed_at_secs: now - 600,
                five_hour: five_hours(9_800, now),
                weekly: week(9_700, end),
                ..Default::default()
            };
            let limited = at_a_limit(provider, before, end);
            let mut after = UsageSnapshot {
                observed_at_secs: now,
                five_hour: five_hours(0, now + 18_000),
                weekly: week(9_700, end),
                ..Default::default()
            };
            assert!(!session_window_renewed(&limited, &after, now));
            after.weekly = week(9_200, end);
            assert!(session_window_renewed(&limited, &after, now));
        }
    }

    // [usage.login] A new week doesn't bring back a session window that ran out.
    #[test]
    fn a_new_week_leaves_the_limit_of_five_hours_alone() {
        let now = 1_800_000_000;
        let (soon, week_end) = (now + 2_400, now + 3 * 86_400);
        let read = |at, session, used, end| UsageSnapshot {
            observed_at_secs: at,
            five_hour: five_hours(session, soon),
            weekly: week(used, end),
            ..Default::default()
        };
        let before = read(now - 600, 9_700, 6_000, week_end);
        let limited = at_a_limit(ProviderKind::Claude, before, soon);
        let after = read(now, 9_800, 100, now + WEEKLY_WINDOW_SECS);
        assert!(!session_window_renewed(&limited, &after, now));
    }

    #[test]
    fn stale_codex_session_limit_needs_a_drop_and_room_on_the_shared_meters() {
        let stale_codex_session_limit = |readiness: &AccountReadiness,
                                         previous: Option<&UsageSnapshot>,
                                         fresh: &UsageSnapshot,
                                         now| {
            let mut account = sample_account("codex:default", "Default", ProviderKind::Codex);
            account.readiness = readiness.clone();
            account.usage = previous.cloned();
            session_window_renewed(&account, fresh, now)
        };
        let now = 1_797_264_777;
        let limit_seen = AccountReadiness::Limited {
            resets_at_secs: Some(1_797_656_435),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        let open_other = UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(4_700),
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

        // A small drop with a fixed or rounded end is not a reset.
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

        // An expired primary reading is stale.
        for reset in [Some(now - 1), Some(now)] {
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
        // [limit.wait] One model's own limit closes the login only for that model. It can't
        // keep the login shut, and its end opens nothing.
        let mut both_capped = capped_week.clone();
        both_capped.groups.clone_from(&full_group.groups);
        for (prior, fresh, open) in [
            (&capped_week, &full_group, true),
            (&both_capped, &full_group, true),
            (&both_capped, &open_other, true),
            (&full_group, &open_other, false),
        ] {
            assert_eq!(
                stale_codex_session_limit(&limit_seen, Some(prior), fresh, now),
                open,
                "from {prior:?} to {fresh:?}"
            );
        }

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
    }

    #[tokio::test]
    async fn native_codex_probe_recognizes_a_reset_with_the_same_weekly_end() {
        let home = unique_temp_dir("codex-stale-limit");
        let codex_dir = home.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let codex_bin = home.join("mock-codex");
        vapor_test_support::write_ready_script(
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
        if [ -f "$CODEX_HOME/limits" ]; then
            reply='"result":'$(cat "$CODEX_HOME/limits")
        else
            reply='"result":{"rateLimits":{"primary":{"usedPercent":47,"windowDurationMins":10080,"resetsAt":1899999999}},"ordinaryUsageAllowed":true,"rateLimitResetCredits":{"availableCount":0,"credits":[]}}'
        fi ;;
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
            Some((BasisPoints(4_700), Some(1_899_999_999)))
        );

        // The session reached its limit between probes. The full reading came
        // later, so the one-hour deadline doesn't match the old weekly reset.
        let now = crate::state::DaemonState::now_secs();
        {
            let mut ledger = state.ledger().write().await;
            ledger
                .note_account_limit(&account.id, now + 3_600, now - 10)
                .unwrap();
            let mut full = account.usage.unwrap();
            full.observed_at_secs = now - 5;
            ledger.update_account_usage(&account.id, full).unwrap();
        }
        let snap = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                "missing-claude",
                codex_bin.to_str().unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snap.accounts[0].readiness, AccountReadiness::Ready);

        // A provider hold survives both a failed read and a cached meter.
        let held = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Your account has been deactivated.".into(),
        };
        {
            let mut ledger = state.ledger().write().await;
            ledger
                .observe_account_readiness(&account.id, held.clone())
                .unwrap();
            ledger.clear_account_usage(&account.id).unwrap();
        }
        fs::create_dir_all(home.join(".config/vapor")).unwrap();
        fs::write(home.join(".config/vapor/usage.json"),
            r#"{"providers":{"codex":{"accounts":[{"id":"default","five_hour":{"usedPercent":5}}]}}}"#).unwrap();
        for (bin, expected) in [
            ("missing-codex", held),
            (codex_bin.to_str().unwrap(), AccountReadiness::Ready),
        ] {
            let snap = state
                .probe_local_usage_with_home_and_bins(&home, "missing-agy", "missing-claude", bin)
                .await
                .unwrap();
            assert_eq!(snap.accounts[0].readiness, expected);
            if bin == "missing-codex" {
                let cached = snap.accounts[0].usage.as_ref().unwrap();
                assert_eq!(cached.five_hour.as_ref().unwrap().used, BasisPoints(500));
            }
        }

        // [usage.actions] After a full week, an empty response, an expired
        // week, or a short window alone must leave the login closed.
        // A current week can report zero left or restore room.
        let week = |used, reset| {
            serde_json::json!({"rateLimits":{"primary":{
                "usedPercent":used, "windowDurationMins":10080, "resetsAt":reset
            }}})
        };
        let full = BasisPoints::FULL;
        let mut limited = None;
        for (answer, expected) in [
            (week(100, now + 86_400), Some(full)),
            (serde_json::json!({}), None),
            (week(47, 1), None),
            (
                serde_json::json!({"rateLimits":{"primary":{
                    "usedPercent":20, "windowDurationMins":300, "resetsAt":now + 600
                }}}),
                None,
            ),
            (week(47, now + 86_400), Some(BasisPoints(4_700))),
        ] {
            let answer = answer.to_string();
            fs::write(codex_dir.join("limits"), &answer).unwrap();
            let rows = state
                .refresh_usage(
                    ProviderKind::Codex,
                    programs("missing-agy", "missing-claude", codex_bin.to_str().unwrap()),
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            let usage = rows.into_iter().next().unwrap().account.usage;
            assert_eq!(usage.is_some(), expected.is_some(), "{answer}");
            assert_eq!(usage.and_then(|u| u.weekly).map(|w| w.used), expected);
            let stored = state.local_snapshot().await.accounts.remove(0);
            if expected == Some(full) {
                assert!(matches!(stored.readiness, AccountReadiness::Limited { .. }));
                limited = Some((stored.readiness, stored.usage));
            } else if expected.is_none() {
                assert_eq!(Some((stored.readiness, stored.usage)), limited, "{answer}");
                // The next automatic read of the same response must not
                // undo the protection.
                let later = state
                    .probe_local_usage_with_home_and_bins(
                        &home,
                        "missing-agy",
                        "missing-claude",
                        codex_bin.to_str().unwrap(),
                    )
                    .await
                    .unwrap()
                    .accounts
                    .remove(0);
                assert_eq!(Some((later.readiness, later.usage)), limited, "{answer}");
            } else {
                assert_eq!(stored.readiness, AccountReadiness::Ready);
            }
        }

        let _ = fs::remove_dir_all(&home);
    }

    /// A login with gigabytes of conversations answered too late for hours, although the
    /// client had written every answer down.
    #[tokio::test]
    async fn the_client_is_asked_only_when_it_wrote_nothing_recent() {
        const NOW: u64 = 1_800_000_000;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("claude");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
cd "$CLAUDE_CONFIG_DIR" || exit 2
if [ "$*" = 'auth status --json' ]; then
    cat status.json
    [ ! -f after.json ] || mv after.json status.json
    exit 0
fi
: > asked
[ ! -f answer.json ] || exec cat answer.json
[ ! -f next.json ] || cp next.json .claude.json
echo 'you@example.com is offline' >&2
exit 3
"#,
            0o700,
        );
        let wrote = |at: u64| {
            serde_json::json!({
                "oauthAccount": {
                    "accountUuid": "account",
                    "organizationUuid": "organization",
                    "emailAddress": "you@example.com",
                },
                "cachedUsageUtilization": {
                    "fetchedAtMs": at * 1_000,
                    "accountUuid": "account",
                    "utilization": {
                        "five_hour": null,
                        "seven_day": {"utilization_precise": 42.5, "resets_at": "2027-01-21T08:00:00Z"},
                        "limits": [],
                    },
                },
            })
            .to_string()
        };
        let status = |organization: &str| {
            serde_json::json!({
                "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
                "orgId": organization, "email": "you@example.com",
                "subscriptionType": "max", "planTier": "max_20x",
            })
            .to_string()
        };
        // A session wrote this one after every other reading. It names no account.
        let gauge = serde_json::json!({"v": 1, "at": NOW - 5, "windows": {
            "seven_day": {"used": 20, "resets_at": 1_800_518_400},
        }});
        let (us, them) = (|| status("organization"), || status("another"));
        // The login, when the client wrote its reading, when it writes the next one, when
        // Vapor's own reading is from, and who is signed in before and after that.
        let logins = [
            ("recent", NOW - 60, None, NOW - 200, [us(), us()]),
            ("held", NOW - 60, None, NOW - 7 * 3_600, [us(), us()]),
            ("released", NOW - 60, None, 0, [us(), us()]),
            ("late", NOW - 400, None, NOW - 400, [us(), us()]),
            ("slow", NOW - 400, Some(NOW + 2), NOW - 400, [us(), us()]),
            ("behind", NOW - 60, None, NOW - 30, [us(), us()]),
            ("another", NOW - 60, None, NOW - 200, [them(), them()]),
            ("silent", NOW - 60, None, NOW - 200, [String::new(), us()]),
            ("switched", NOW - 60, None, NOW - 200, [us(), them()]),
        ];
        let accounts: Vec<_> = logins
            .iter()
            .map(|(name, last, next, known, [before, after])| {
                let folder = dir.path().join(name);
                fs::create_dir(&folder).unwrap();
                fs::write(folder.join(".claude.json"), wrote(*last)).unwrap();
                if let Some(next) = next {
                    fs::write(folder.join("next.json"), wrote(*next)).unwrap();
                }
                fs::write(folder.join("usage-gauge.json"), gauge.to_string()).unwrap();
                fs::write(folder.join("status.json"), before).unwrap();
                fs::write(folder.join("after.json"), after).unwrap();
                if *name == "silent" {
                    let limits = "Current week (all models): 90% used";
                    let answer = serde_json::json!({"num_turns": 0, "result": limits});
                    fs::write(folder.join("answer.json"), answer.to_string()).unwrap();
                }
                let mut row = sample_account(name, name, ProviderKind::Claude);
                row.config_dir = Some(folder.to_str().unwrap().into());
                row.usage = Some(UsageSnapshot {
                    observed_at_secs: *known,
                    five_hour: None,
                    weekly: None,
                    groups: vec![],
                    earned_reset_available: false,
                });
                if *name == "held" {
                    row.readiness = vapor_core::ranking::hold_readiness("later".into(), None);
                }
                if *name == "released" {
                    row.usage = None;
                }
                row
            })
            .collect();
        let payers = Payers::default();
        payers.require_fresh(&AccountId("released".into()));
        // The service can restart between releasing the login and reading it.
        let mut pool = PoolSnapshot {
            generated_at_secs: NOW,
            accounts: accounts.clone(),
            leases: vec![],
            metadata: Default::default(),
        };
        payers.save(&mut pool);
        let payers = Payers::default();
        payers.restore(&pool);
        let pass = probe_observations(
            &accounts,
            dir.path(),
            NOW,
            &programs("missing-agy", bin.to_str().unwrap(), "missing-codex"),
            ProbeScope {
                collect_identity: true,
                payers: Some(&payers),
                ..Default::default()
            },
        )
        .await;
        let found: Vec<_> = logins
            .iter()
            .map(|(name, ..)| {
                let id = AccountId((*name).into());
                let seen = pass.observations.iter().find(|o| o.account.id == id);
                let read = seen.map(|seen| {
                    assert!(seen.native && seen.identity.is_some() && seen.login.is_some());
                    let usage = seen.account.usage.as_ref().unwrap();
                    assert_eq!(usage.weekly.as_ref().unwrap().used, BasisPoints(4_250));
                    NOW - usage.observed_at_secs
                });
                let asked = dir.path().join(name).join("asked").exists();
                (
                    *name,
                    asked,
                    read,
                    pass.trouble.get(&id).map(String::as_str),
                )
            })
            .collect();
        let offline = Some("Claude Code stopped with exit status: 3");
        assert_eq!(
            found,
            [
                ("recent", false, Some(60), None),
                ("held", false, Some(60), None),
                ("released", true, None, offline),
                ("late", true, None, offline),
                ("slow", true, Some(0), None),
                ("behind", true, None, offline),
                ("another", true, None, offline),
                ("silent", false, None, Some(NOT_SAID)),
                ("switched", false, None, None),
            ]
        );
    }

    /// Whoever asked for a pass got the old numbers of every login while one didn't answer.
    #[tokio::test]
    async fn a_login_that_never_answers_cannot_hold_the_pass() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("claude");
        let asked = home.path().join("asked");
        // It gives up after a while. The end of the test takes the folder away, and with that
        // it stops at once.
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
[ "$1" != auth ] || exec echo '{"loggedIn":true,"orgId":"fixture"}'
cd "$CLAUDE_CONFIG_DIR" || exit 2
: > asked
tries=0
while [ -f asked ] && [ "$tries" -lt 500 ]; do
    tries=$((tries + 1))
    sleep 0.01
done
rm -f asked
exit 3
"#,
            0o700,
        );
        let config = home.path().join(".config/vapor");
        fs::create_dir_all(&config).unwrap();
        let capacity =
            r#"{"codex": {"accounts": [{"id": "quick", "five_hour": {"usedPercent": 20}}]}}"#;
        fs::write(config.join("usage.json"), capacity).unwrap();
        let mut slow = sample_account("claude:slow", "slow", ProviderKind::Claude);
        slow.config_dir = Some(home.path().to_str().unwrap().into());
        let accounts = [slow, codex_account(home.path(), "quick")];
        let bins = programs("missing-agy", bin.to_str().unwrap(), "missing-codex");
        let pass = probe_observations(
            &accounts,
            home.path(),
            1_700_000_000,
            &bins,
            ProbeScope::default(),
        );
        // A failed launch cannot create the marker. Report that failure
        // instead of waiting for a client that has already gone away.
        tokio::pin!(pass);
        tokio::select! {
            early = &mut pass => panic!("probe ended before asking: {:?}", early.trouble),
            _ = until_exists(&asked) => {}
        }
        tokio::time::pause();
        tokio::time::advance(LOGIN_WITHIN).await;
        let pass = pass.await;
        assert!(asked.exists(), "the pass waited until the client gave up");
        let read: Vec<_> = pass.observations.iter().map(|o| &o.account.id).collect();
        assert_eq!(read, [&accounts[1].id]);
        assert_eq!(pass.trouble[&accounts[0].id], TOO_LONG);
    }

    /// On a Mac that builds in other windows, every answer takes many times as long.
    #[tokio::test]
    async fn a_slow_login_gets_its_reading() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("claude");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
[ "$1" != auth ] || exec echo '{"loggedIn":true,"orgId":"fixture"}'
cd "$CLAUDE_CONFIG_DIR" || exit 2
: > asked
tries=0
while [ ! -f ready ] && [ "$tries" -lt 500 ]; do
    tries=$((tries + 1))
    sleep 0.01
done
echo '{"num_turns":0,"result":"Current week (all models): 90% used"}'
"#,
            0o700,
        );
        let mut slow = sample_account("claude:slow", "slow", ProviderKind::Claude);
        slow.config_dir = Some(home.path().to_str().unwrap().into());
        let accounts = [slow];
        let bins = programs("missing-agy", bin.to_str().unwrap(), "missing-codex");
        let pass = probe_observations(
            &accounts,
            home.path(),
            1_700_000_000,
            &bins,
            ProbeScope::default(),
        );
        let asked = home.path().join("asked");
        tokio::pin!(pass);
        tokio::select! {
            early = &mut pass => panic!("probe ended before asking: {:?}", early.trouble),
            _ = until_exists(&asked) => {}
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(40)).await;
        tokio::time::resume();
        fs::write(home.path().join("ready"), "").unwrap();
        let pass = pass.await;
        assert!(pass.trouble.is_empty(), "{:?}", pass.trouble);
        let usage = pass.observations[0].account.usage.as_ref().unwrap();
        assert_eq!(usage.weekly.as_ref().unwrap().used, BasisPoints(9_000));
    }

    /// One account used up its five hours. Then another one signed in at the same place, with a
    /// plan that has only a week.
    #[tokio::test]
    #[ignore = "polls the mock client across seven daemon starts (scripts/long-tests.sh)"]
    async fn a_limit_stays_with_the_account_that_reached_it() {
        use crate::state::DaemonState;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("claude");
        let status = "#!/bin/sh\ncat \"$CLAUDE_CONFIG_DIR/status.json\"\n";
        vapor_test_support::write_ready_script(&bin, status, 0o700);
        let folder = home.path().join("login");
        fs::create_dir(&folder).unwrap();
        let sign_in = |organization: &str, email: &str, five_hour: Value| {
            // Without how they signed in, nothing asks the browser for an offer.
            let status = serde_json::json!({
                "loggedIn": true, "orgId": organization, "email": email,
            });
            let settings = serde_json::json!({
                "oauthAccount": {
                    "accountUuid": "account",
                    "organizationUuid": organization,
                    "emailAddress": "you@example.com",
                },
                "cachedUsageUtilization": {
                    "fetchedAtMs": DaemonState::now_secs() * 1_000,
                    "accountUuid": "account",
                    "utilization": {
                        "five_hour": five_hour,
                        "seven_day": {"utilization_precise": 0, "resets_at": null},
                        "limits": [],
                    },
                },
            });
            fs::write(folder.join("status.json"), status.to_string()).unwrap();
            fs::write(folder.join(".claude.json"), settings.to_string()).unwrap();
        };
        let pool = home.path().join("pool.json");
        // The daemon starts again before every pass. A session can reach a limit before it.
        let read = |session: bool| {
            let (pool, folder, bin, home) = (&pool, &folder, &bin, home.path());
            async move {
                let host = vapor_proto::HostId("here".into());
                let state =
                    DaemonState::load_for_host(Default::default(), Some(pool.clone()), None, host)
                        .unwrap();
                if state.snapshot().await.accounts.is_empty() {
                    let mut row = sample_account("claude:a", "a", ProviderKind::Claude);
                    row.config_dir = Some(folder.to_str().unwrap().into());
                    state.upsert_account(row).await.unwrap();
                }
                if session {
                    let (id, now) = (AccountId("claude:a".into()), DaemonState::now_secs());
                    let mut ledger = state.ledger().write().await;
                    ledger.note_account_limit(&id, now + 3_600, now).unwrap();
                }
                let bin = bin.to_str().unwrap();
                let pass = state
                    .probe_local_usage_with_home_and_bins(home, "missing", bin, "missing")
                    .await
                    .unwrap();
                let row = &pass.accounts[0];
                let five_hours = row.usage.as_ref().unwrap().five_hour.is_some();
                (
                    five_hours,
                    row.readiness != vapor_proto::AccountReadiness::Ready,
                )
            }
        };
        let resets_at = vapor_update::rfc3339(DaemonState::now_secs() + 3_600);
        sign_in(
            "first",
            "you@example.com",
            serde_json::json!({"utilization_precise": 100, "resets_at": resets_at}),
        );
        assert_eq!(read(false).await, (true, true));
        // The client can leave a limit out, or write the address differently. That alone doesn't
        // end the limit.
        sign_in("first", "You@Example.com", Value::Null);
        assert_eq!(read(false).await, (true, true));
        assert_eq!(read(false).await, (true, true));
        // An older pool has no evidence that the previous meter belongs to this login.
        let mut old = crate::state::load_snapshot(&pool).unwrap();
        assert!(old.metadata.remove(Payers::KEY).is_some());
        crate::state::save_snapshot_atomic(&pool, &old).unwrap();
        sign_in("second", "you@example.com", Value::Null);
        assert_eq!(read(false).await, (false, false));
        assert_eq!(read(true).await, (false, true));
        assert_eq!(read(false).await, (false, true));
        sign_in("third", "you@example.com", Value::Null);
        assert_eq!(read(false).await, (false, false));
    }

    #[test]
    fn a_small_fall_in_use_is_no_news() {
        let usage = |used: u16, resets: u64| {
            let window = QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(resets),
                window_secs: WEEKLY_WINDOW_SECS,
            };
            UsageSnapshot {
                observed_at_secs: 1,
                five_hour: None,
                weekly: Some(window.clone()),
                groups: vec![vapor_proto::QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: Some(window),
                }],
                earned_reset_available: false,
            }
        };
        for (before, after, resets, kept) in [
            (600, 500, 9_000, 600),
            (600, 700, 9_000, 700),
            (400, 200, 9_000, 400),
            (400, 0, 9_000, 0),
            // A claimed reset, another week, and room in a full one.
            (600, 0, 9_000, 0),
            (600, 500, 9_100, 500),
            (10_000, 9_960, 9_000, 9_960),
        ] {
            let mut next = usage(after, resets);
            hold_use(&usage(before, 9_000), &mut next);
            assert_eq!(next, usage(kept, resets), "{before} to {after}");
        }
    }

    #[test]
    fn trouble_lasts_until_the_login_answers() {
        let trouble = Trouble::default();
        let id = |name: &str| AccountId(name.into());
        let found = |names: &[&str]| names.iter().map(|n| (id(n), "slow".to_owned())).collect();
        let known = || {
            trouble
                .0
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        trouble.note(found(&["a", "b"]), None);
        // A pass over one login says nothing about the others.
        trouble.note(found(&[]), Some(&BTreeSet::from([id("a")])));
        assert_eq!(known(), [id("b")]);
        trouble.note(found(&["c"]), None);
        assert_eq!(known(), [id("c")]);
    }

    #[test]
    fn a_partial_meter_preserves_only_active_limits_and_their_age() {
        let weekly = UsageSnapshot {
            observed_at_secs: 100,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: None,
                window_secs: WEEKLY_WINDOW_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        };
        let mut next = UsageSnapshot {
            observed_at_secs: 950,
            weekly: None,
            five_hour: Some(QuotaWindow {
                used: BasisPoints(500),
                resets_at_secs: Some(2000),
                window_secs: FIVE_HOUR_WINDOW_SECS,
            }),
            ..weekly.clone()
        };
        let session = next.clone();
        assert!(retain_claude_limits(&weekly, &mut next, 950, true));
        assert_eq!(next.observed_at_secs, weekly.observed_at_secs);
        assert_eq!(next.weekly, weekly.weekly);
        let mut expired = session.clone();
        assert!(!retain_claude_limits(&next, &mut expired, 1001, true));
        assert_eq!(expired, session);
        let mut current = weekly.clone();
        current.weekly.as_mut().unwrap().used = BasisPoints(2500);
        assert!(!retain_claude_limits(&weekly, &mut current, 950, true));
        assert!(!retain_claude_limits(&current, &mut expired, 950, true));

        // An older, dated week must not shorten a new undated session limit.
        current.weekly = Some(QuotaWindow {
            resets_at_secs: Some(4000),
            ..weekly.weekly.unwrap()
        });
        let mut full = session;
        full.observed_at_secs = 2000;
        let bar = full.five_hour.as_mut().unwrap();
        bar.used = BasisPoints::FULL;
        bar.resets_at_secs = None;
        assert!(retain_claude_limits(&current, &mut full, 2000, true));
        assert_eq!(full.observed_at_secs, 2000);
        assert_eq!(full.weekly, current.weekly);
    }

    #[test]
    fn a_cache_cannot_shorten_either_limit_in_a_mixed_reading() {
        use vapor_core::ranking::window_limit_until;

        let now = 2_000;
        let sample = |at, kind| UsageSnapshot {
            observed_at_secs: at,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(5_000),
                window_secs: FIVE_HOUR_WINDOW_SECS,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: kind,
                window_secs: WEEKLY_WINDOW_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        };
        let deadline = |reading: &UsageSnapshot| {
            reading
                .weekly
                .as_ref()
                .and_then(|bar| window_limit_until(bar, reading.observed_at_secs, now))
        };
        for at in [now - 800, now - 1, now] {
            for prior in [None, Some(now + 1), Some(4_000)] {
                let previous = sample(now - 20, prior);
                for candidate in [None, Some(now), Some(now + 10), Some(6_000)] {
                    let mut cached = sample(at, candidate);
                    cached.five_hour = None;
                    let expected = deadline(&previous).max(deadline(&cached));
                    assert!(retain_claude_limits(&previous, &mut cached, now, false));
                    assert_eq!(deadline(&cached), expected);
                    assert_eq!(cached.five_hour, previous.five_hour);
                }
            }
        }
    }

    #[tokio::test]
    #[ignore = "polls mock clients for seventeen profiles (scripts/long-tests.sh)"]
    async fn native_claude_probe_lifts_session_limit_on_model_only_cap_and_preserves_timed_hold() {
        let home = unique_temp_dir("claude-model-limit-probe");
        let claude_bin = home.join("mock-claude");
        vapor_test_support::write_ready_script(
            &claude_bin,
            r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
    if [ -f "$CLAUDE_CONFIG_DIR/status.json" ]; then
        exec cat "$CLAUDE_CONFIG_DIR/status.json"
        exit 0
    fi
    printf '{"loggedIn":true,"orgId":"fixture"}\n'
    exit 0
fi
exec cat "$CLAUDE_CONFIG_DIR/usage.json"
"#,
            0o755,
        );

        let now = crate::state::DaemonState::now_secs();
        let format_time = |ts: u64| {
            let day_secs = ts % 86_400;
            let hour24 = day_secs / 3_600;
            let min = (day_secs % 3_600) / 60;
            let hour12 = match hour24 % 12 {
                0 => 12,
                h => h,
            };
            let suffix = if hour24 < 12 { "am" } else { "pm" };
            format!("{hour12}:{min:02}{suffix}")
        };
        let session_reset = format!("{} (UTC)", format_time(now + 3_600));
        let week_ts = now / 60 * 60 + 4 * 86_400;
        let weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
            [((week_ts / 86_400) + 4).rem_euclid(7) as usize];
        let week_reset = format!("{weekday} at {} (UTC)", format_time(week_ts));

        let write_profile = |name: &str, body: &str| {
            let dir = home.join(name);
            fs::create_dir_all(&dir).unwrap();
            let payload = serde_json::json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "num_turns": 0,
                "total_cost_usd": 0,
                "duration_api_ms": 0,
                "modelUsage": {},
                "usage": { "input_tokens": 0, "output_tokens": 0 },
                "result": body,
            });
            fs::write(dir.join("usage.json"), payload.to_string()).unwrap();
            dir.to_string_lossy().into_owned()
        };

        let fable_only_body = format!(
            "Current session: 10% used · resets {session_reset}\n\
             Current week (all models): 54% used · resets {week_reset}\n\
             Current week (fable): 100% used · resets {week_reset}"
        );
        let weekly_full_body = format!(
            "Current session: 10% used · resets {session_reset}\n\
             Current week (all models): 100% used · resets {week_reset}\n\
             Current week (fable): 100% used · resets {week_reset}"
        );
        let five_hour_full_body = format!(
            "Current session: 100% used · resets {session_reset}\n\
             Current week (all models): 54% used · resets {week_reset}\n\
             Current week (fable): 100% used · resets {week_reset}"
        );
        let all_models_capped_body = format!(
            "Current session: 10% used · resets {session_reset}\n\
             Current week (all models): 54% used · resets {week_reset}\n\
             Current week (fable): 100% used · resets {week_reset}\n\
             Current week (opus): 100% used · resets {week_reset}\n\
             Current week (sonnet): 100% used · resets {week_reset}"
        );
        let missing_five_hour_body = format!(
            "Current week (all models): 54% used · resets {week_reset}\n\
             Current week (fable): 100% used · resets {week_reset}"
        );

        let state = crate::state::DaemonState::new(Default::default(), None, None);
        let add_account = |id: &str, profile: &str, body: &str| {
            let mut acc = sample_account(id, id, ProviderKind::Claude);
            acc.config_dir = Some(write_profile(profile, body));
            acc
        };
        let specs = [
            ("claude:fable", "p-fable", &fable_only_body),
            ("claude:pre-limit", "p-pre-limit", &fable_only_body),
            ("claude:held-limit", "p-held-limit", &fable_only_body),
            ("claude:held-only", "p-held-only", &fable_only_body),
            ("claude:weekly-full", "p-weekly-full", &weekly_full_body),
            ("claude:five-full", "p-five-full", &five_hour_full_body),
            ("claude:all-capped", "p-all-capped", &all_models_capped_body),
            ("claude:no-5h", "p-no-5h", &missing_five_hour_body),
        ];
        for (id, profile, body) in specs {
            state
                .upsert_account(add_account(id, profile, body))
                .await
                .unwrap();
        }

        // Whether another model has room is independent of plan and reset offers.
        let weekly_only = format!(
            "You are currently using your subscription to power your Claude Code usage\n\n{missing_five_hour_body}"
        );
        let fable_open = weekly_only.replace("100% used", "92% used");
        let full_week = weekly_only.replace("54% used", "100% used");
        for (name, tier, body) in [
            ("weekly-only", "max_20x", &weekly_only),
            ("recent-session", "max_20x", &weekly_only),
            ("longer-week", "max_20x", &full_week),
            ("fable-open", "max_20x", &fable_open),
            ("smaller-plan", "max_5x", &weekly_only),
            ("offered", "max_20x", &weekly_only),
            ("partial", "max_20x", &missing_five_hour_body),
            ("other-reset", "max_20x", &weekly_only),
        ] {
            let mut acc = add_account(&format!("claude:{name}"), name, body);
            if name == "offered" {
                fs::write(
                    home.join(name).join(".claude.json"),
                    r#"{"cachedGrowthBookFeatures":{"tengu_cedar_ember":{"enabled":true}}}"#,
                )
                .unwrap();
            }
            if matches!(name, "recent-session" | "longer-week") {
                acc.usage = Some(UsageSnapshot {
                    observed_at_secs: now - 20,
                    five_hour: Some(QuotaWindow {
                        used: BasisPoints::FULL,
                        resets_at_secs: Some(now + 3_600),
                        window_secs: 18_000,
                    }),
                    weekly: None,
                    groups: vec![],
                    earned_reset_available: false,
                });
            }
            let status = serde_json::json!({
                "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
                "orgId": "test", "accountId": name, "subscriptionType": "max", "planTier": tier,
            });
            fs::write(home.join(name).join("status.json"), status.to_string()).unwrap();
            if acc.usage.is_some() {
                state.usage_payers().note(&acc.id, payer(&status));
            }
            state.upsert_account(acc).await.unwrap();
        }

        let mut manual = add_account(
            "claude:manual",
            "p-manual",
            &format!(
                "Current session: 10% used · resets {session_reset}\nCurrent week (all models): 8% used · resets {week_reset}"
            ),
        );
        let old_reset = week_ts;
        manual.usage = Some(UsageSnapshot {
            observed_at_secs: now - 20,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(old_reset),
                window_secs: WEEKLY_WINDOW_SECS,
            }),
            ..Default::default()
        });
        let id = manual.id.clone();
        state.usage_payers().note(
            &id,
            payer(&serde_json::json!({"loggedIn":true, "orgId":"fixture"})),
        );
        state.upsert_account(manual).await.unwrap();
        state
            .ledger()
            .write()
            .await
            .note_account_limit(&id, old_reset, now - 10)
            .unwrap();

        let longer = AccountId("claude:longer-week".into());
        state
            .ledger()
            .write()
            .await
            .sync_meter_readiness(&longer, now);
        let hold_until = now + 600;
        for held in ["claude:held-limit", "claude:held-only"] {
            state
                .hold_account_until(
                    &AccountId(held.into()),
                    "maintenance".into(),
                    Some(hold_until),
                )
                .await
                .unwrap();
        }
        {
            let mut ledger = state.ledger().write().await;
            for limited in [
                "claude:fable",
                "claude:held-limit",
                "claude:weekly-full",
                "claude:five-full",
                "claude:all-capped",
                "claude:no-5h",
                "claude:weekly-only",
                "claude:recent-session",
                "claude:fable-open",
                "claude:smaller-plan",
                "claude:offered",
                "claude:partial",
            ] {
                ledger
                    .note_account_limit(&AccountId(limited.into()), week_ts, now - 10)
                    .unwrap();
            }
            ledger
                .note_account_limit(
                    &AccountId("claude:other-reset".into()),
                    week_ts + 3600,
                    now - 10,
                )
                .unwrap();
            // Observed before/at `limit_noted_at` (`now + 60` > probe time): must stay Limited.
            ledger
                .note_account_limit(&AccountId("claude:pre-limit".into()), week_ts, now + 60)
                .unwrap();
        }

        let snap = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                claude_bin.to_str().unwrap(),
                "missing-codex",
            )
            .await
            .unwrap();
        let by_id = |id: &str| snap.accounts.iter().find(|a| a.id.0 == id).unwrap();
        assert_eq!(by_id("claude:manual").readiness, AccountReadiness::Ready);

        // A weekly-only report cannot erase an unexpired session limit.
        // A second identical reading must not be able to lift it, either.
        let single = crate::state::DaemonState::new(Default::default(), None, None);
        let first = by_id("claude:recent-session");
        single.upsert_account(first.clone()).await.unwrap();
        single.usage_payers().note(
            &first.id,
            state.usage_payers().known().get(&first.id).cloned(),
        );
        let reprobe = || {
            single.probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                claude_bin.to_str().unwrap(),
                "missing-codex",
            )
        };
        // A missing native result can fall back to a dated cache with
        // only a weekly bar. Follow it with another native reading.
        let cache = home.join(".config/vapor");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("usage.json"), serde_json::json!({
            "observed_at_secs": now-1,
            "providers":{"claude":{"accounts":[{"id":"recent-session","weekly":{"usedPercent": 37}}]}}
        }).to_string()).unwrap();
        fs::write(home.join("recent-session/usage.json"), "{}").unwrap();
        let cached = reprobe().await.unwrap();
        let bars = cached.accounts[0].usage.as_ref().unwrap();
        assert_eq!(bars.weekly.as_ref().unwrap().used, BasisPoints(3700));
        write_profile("recent-session", &weekly_only);
        let again = reprobe().await.unwrap();
        let recent = &again.accounts[0];
        assert!(
            matches!(recent.readiness, AccountReadiness::Limited { .. }),
            "lost session limit"
        );
        let retained = recent.usage.as_ref().unwrap();
        assert_eq!(retained.observed_at_secs, now - 20);
        assert_eq!(
            retained.five_hour.as_ref().unwrap().resets_at_secs,
            Some(now + 3_600)
        );
        assert_eq!(retained.weekly.as_ref().unwrap().used, BasisPoints(5400));
        assert_eq!(single.spare_capacity(&first.id, None).await, None);
        let readings = probe_observations(
            std::slice::from_ref(recent),
            &home,
            now,
            &programs("missing-agy", claude_bin.to_str().unwrap(), "missing-codex"),
            ProbeScope {
                collect_identity: true,
                payers: Some(single.usage_payers()),
                ..Default::default()
            },
        )
        .await
        .observations;
        assert_eq!(readings.len(), 1);
        let merged = &readings[0];
        assert!(!merged.native && merged.identity.is_none() && merged.summary_windows.is_none());
        assert!(
            !merged
                .account
                .usage
                .as_ref()
                .unwrap()
                .earned_reset_available
        );
        write_profile("recent-session", &fable_only_body);
        let explicit = reprobe().await.unwrap();
        assert_eq!(explicit.accounts[0].readiness, AccountReadiness::Ready);

        // A cache written between the two probes must not replace the
        // newly full week when the next native check fails.
        let first_full = by_id(&longer.0);
        let after = crate::state::DaemonState::new(Default::default(), None, None);
        after.upsert_account(first_full.clone()).await.unwrap();
        after
            .usage_payers()
            .note(&longer, state.usage_payers().known().get(&longer).cloned());
        fs::write(cache.join("usage.json"), serde_json::json!({
            "observed_at_secs": now - 1,
            "providers":{"claude":{"accounts":[{"id":"longer-week","weekly":{"usedPercent": 37}}]}}
        }).to_string()).unwrap();
        fs::write(home.join("longer-week/usage.json"), "{}").unwrap();
        let fallback = after
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                claude_bin.to_str().unwrap(),
                "missing-codex",
            )
            .await
            .unwrap();
        for observed in [first_full, &fallback.accounts[0]] {
            let mut ledger = vapor_core::lease::PoolLedger::new();
            ledger.upsert_account(observed.clone());
            let at = now + 3_600;
            ledger.expire_limits(at);
            let row = ledger.get_account(&longer).unwrap();
            assert!(
                !vapor_core::ranking::is_account_eligible(row, state.host_id(), &[], false, at),
                "the longer weekly restriction was dropped"
            );
            assert_eq!(
                vapor_core::lease::account_quota_deadline(row, at),
                Some(week_ts)
            );
            ledger.expire_limits(week_ts);
            assert!(vapor_core::ranking::is_account_eligible(
                ledger.get_account(&longer).unwrap(),
                state.host_id(),
                &[],
                false,
                week_ts
            ));
        }

        for name in ["smaller-plan", "offered", "no-5h", "partial", "other-reset"] {
            let row = by_id(&format!("claude:{name}"));
            assert_eq!(row.readiness, AccountReadiness::Ready, "{name}");
            let at = row.usage.as_ref().unwrap().observed_at_secs;
            assert!(vapor_providers::claude_usage::model_limit(
                row,
                Some("fable"),
                at
            ));
            assert!(!vapor_providers::claude_usage::model_limit(
                row,
                Some("opus"),
                at
            ));
        }
        // A refusal with no full meter lasts only until the next native reading.
        assert_eq!(
            by_id("claude:fable-open").readiness,
            AccountReadiness::Ready
        );
        let weekly = by_id("claude:weekly-only");
        assert_eq!(weekly.readiness, AccountReadiness::Ready);
        let weekly_usage = weekly.usage.as_ref().unwrap();
        assert!(weekly_usage.five_hour.is_none());
        assert!(vapor_providers::claude_usage::model_limit(
            weekly,
            Some("fable"),
            weekly_usage.observed_at_secs
        ));
        assert!(!vapor_providers::claude_usage::model_limit(
            weekly,
            Some("sonnet"),
            weekly_usage.observed_at_secs
        ));

        let fable = by_id("claude:fable");
        assert_eq!(fable.readiness, AccountReadiness::Ready);
        let fable_usage = fable.usage.as_ref().unwrap();
        assert!(
            fable_usage
                .five_hour
                .as_ref()
                .unwrap()
                .resets_at_secs
                .is_some()
        );
        assert!(
            fable_usage
                .weekly
                .as_ref()
                .unwrap()
                .resets_at_secs
                .is_some()
        );
        assert!(vapor_providers::claude_usage::model_limit(
            fable,
            Some("fable"),
            fable_usage.observed_at_secs
        ));
        assert!(!vapor_providers::claude_usage::model_limit(
            fable,
            Some("opus"),
            fable_usage.observed_at_secs
        ));

        for held in ["claude:held-limit", "claude:held-only"] {
            assert!(
                vapor_core::ranking::timed_hold(&by_id(held).readiness),
                "{held} should stay under its timed hold"
            );
        }
        // When the timed hold expires, `claude:held-limit` restores `Ready` instead of
        // re-entering the 4-day `LIMIT_SEEN` cooldown.
        {
            let mut ledger = state.ledger().write().await;
            ledger.expire_limits(hold_until);
            assert_eq!(
                ledger
                    .get_account(&AccountId("claude:held-limit".into()))
                    .unwrap()
                    .readiness,
                AccountReadiness::Ready
            );
        }

        for stayed in [
            "claude:pre-limit",
            "claude:weekly-full",
            "claude:five-full",
            "claude:all-capped",
        ] {
            assert!(
                matches!(
                    &by_id(stayed).readiness,
                    AccountReadiness::Limited { reason, .. } if reason == vapor_core::ranking::LIMIT_SEEN
                ),
                "{stayed} should stay Limited, got {:?}",
                by_id(stayed).readiness
            );
        }

        let _ = fs::remove_dir_all(&home);
    }

    /// A session said that Fable's week is used up. Everything else has room, so the login
    /// goes on for the other models, whatever its plan is, also without a folder of its own,
    /// and while a reset is on offer.
    #[tokio::test]
    async fn a_refusal_by_one_model_never_closes_the_whole_login() {
        const TEST: &str = "probe::tests::a_refusal_by_one_model_never_closes_the_whole_login";
        const CHILD: &str = "VAPORD_TEST_ONE_MODEL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join("claude");
            vapor_test_support::write_ready_script(
                &bin,
                r#"#!/bin/sh
cd "${CLAUDE_CONFIG_DIR:-$HOME/.claude}" || exit 2
[ "$1" != auth ] || exec cat status.json
exec cat usage.json
"#,
                0o755,
            );
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .envs([(CHILD, "1"), ("PATH", "/usr/bin:/bin")])
                .env("HOME", home.path())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            let failed = String::from_utf8_lossy(&ended.stderr);
            assert!(
                ended.status.success() && said.contains("1 passed"),
                "{said}\n{failed}"
            );
            return;
        }

        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let now = crate::state::DaemonState::now_secs();
        let week_end = now / 3_600 * 3_600 + 4 * 86_400;
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let day = days[(week_end / 86_400 + 4) as usize % 7];
        let hour = week_end / 3_600 % 24;
        let half = if hour < 12 { "am" } else { "pm" };
        let resets = format!("resets {day} at {}:00{half} (UTC)", (hour + 11) % 12 + 1);
        let report = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
            "total_cost_usd": 0, "duration_api_ms": 0, "modelUsage": {},
            "usage": {"input_tokens": 0, "output_tokens": 0},
            "result": format!(
                "You are currently using your subscription to power your Claude Code usage\n\n\
                 Current week (all models): 54% used · {resets}\n\
                 Current week (fable): 100% used · {resets}"
            ),
        });
        let state = crate::state::DaemonState::new(Default::default(), None, None);
        for (name, folder, plan, offer) in [
            ("known", "known", "max_20x", false),
            ("without-a-folder", ".claude", "max_20x", false),
            ("smaller-plan", "smaller", "max_5x", false),
            ("reset-on-offer", "offer", "max_20x", true),
        ] {
            let folder = home.join(folder);
            fs::create_dir(&folder).unwrap();
            let status = serde_json::json!({
                "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
                "orgId": "test", "accountId": name, "subscriptionType": "max", "planTier": plan,
            });
            let settings = serde_json::json!({
                "cachedGrowthBookFeatures": {"tengu_cedar_ember": {"enabled": offer}},
            });
            fs::write(folder.join("status.json"), status.to_string()).unwrap();
            fs::write(folder.join("usage.json"), report.to_string()).unwrap();
            fs::write(folder.join(".claude.json"), settings.to_string()).unwrap();
            let mut row = sample_account(name, name, ProviderKind::Claude);
            if name != "without-a-folder" {
                row.config_dir = Some(folder.to_str().unwrap().into());
            }
            let id = row.id.clone();
            state.upsert_account(row).await.unwrap();
            let mut ledger = state.ledger().write().await;
            ledger.note_account_limit(&id, week_end, now - 10).unwrap();
        }
        let bin = home.join("claude");
        let pass = state
            .probe_local_usage_with_home_and_bins(
                &home,
                "missing-agy",
                bin.to_str().unwrap(),
                "missing-codex",
            )
            .await
            .unwrap();
        let mut closed = Vec::new();
        for row in &pass.accounts {
            let usage = row.usage.as_ref().expect(&row.id.0);
            assert_eq!(usage.weekly.as_ref().unwrap().used, BasisPoints(5_400));
            assert_eq!(usage.groups[0].weekly.as_ref().unwrap().used.0, 10_000);
            if row.readiness != AccountReadiness::Ready {
                closed.push(row.id.0.as_str());
            }
        }
        assert!(
            closed.is_empty(),
            "only Fable is used up, but these logins are closed for every model: {closed:?}"
        );
    }
}
