// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Choose one authorized route before the durable reservation. There is no
//! path from a launch, timeout, parse failure or charge back to selection.
use super::*;
use automatic::opencode;
use vapor_providers::digest::{self, Skip, Usage};

type Seat = (ModelRoute, AccountRecord, Lease, Headroom);
enum Helper {
    Subscription(Box<Seat>),
    Local(opencode::LocalModel),
    Flash(Box<vapor::SummaryRoute>),
}

// Dispatch consumes the pair. Callers cannot substitute the full input
// after a smaller excerpt was the only one that fit the reservation.
pub(super) struct Selection<'i> {
    helper: Helper,
    input: &'i Input<'i>,
}

pub(super) struct Receipt {
    pub(super) attempt: Attempt,
    pub(super) charge: Charge,
}

pub(super) enum Charge {
    Subscription(pricing::Reference),
    Local,
    Router(u64),
}

impl Job<'_> {
    /// Only the source login may write for a separate session. Fail closed
    /// for a removed login, too. Recheck after any model discovery.
    fn can_share(&self) -> bool {
        self.state
            .hold_summary_sharing(&self.approval.job.record)
            .is_some()
    }

    pub(super) fn fallbacks(&self) -> &[Fallback] {
        &self.approval.job.policy.fallbacks
    }

    pub(super) async fn choose<'i>(
        &self,
        session: SessionId,
        input: &'i Input<'i>,
        abbreviated: Option<&'i Input<'i>>,
    ) -> Result<Selection<'i>, &'static str> {
        let reader = self.state.clone();
        let (local_summaries_on, preferred_local) = crate::blocking::run(move || {
            let on =
                crate::settings::is_on(&reader, vapor_proto::settings::Setting::LocalSummaries);
            let preferred = crate::settings::local_model(&reader);
            (on, preferred)
        })
        .await
        .unwrap_or((false, None));

        // When the person enabled local summaries and the source login allows
        // sharing, try local Ollama before spending subscription usage.
        let tried_local_first = local_summaries_on
            && self.fallbacks().contains(&Fallback::Opencode)
            && self.can_share();
        if tried_local_first {
            if !automatic::current(self.state, &self.approval).await {
                return Err("withdrawn");
            }
            if let Some((model, input)) =
                opencode::probe(preferred_local.as_deref(), input, abbreviated).await
            {
                return Ok(Selection {
                    helper: Helper::Local(model),
                    input,
                });
            }
        }

        let choice = &self.approval.job.policy.choice;
        let own = self.login();
        let first = qualified(
            self.state,
            self.db,
            &self.grant,
            session.clone(),
            own.as_ref(),
            choice,
        );
        let mut blocked = match first.await {
            Ok(seat) => {
                return Ok(Selection {
                    helper: Helper::Subscription(Box::new(seat)),
                    input,
                });
            }
            Err(reason) => reason,
        };
        let mut deferred = Vec::new();
        if blocked == "login" || retryable(blocked) {
            deferred.push(ProviderKind::Claude);
        }
        for &destination in self.fallbacks() {
            if !automatic::current(self.state, &self.approval).await {
                return Err("withdrawn");
            }
            let family = match destination {
                Fallback::FlashZdr | Fallback::Opencode if !self.can_share() => continue,
                Fallback::FlashZdr => {
                    if let Some(route) =
                        vapor::SummaryRoute::prepare(self.grant.max_microfuel).await
                    {
                        return Ok(Selection {
                            helper: Helper::Flash(Box::new(route)),
                            input,
                        });
                    }
                    blocked = deferral(blocked, "capacity");
                    continue;
                }
                Fallback::Opencode if tried_local_first => continue,
                Fallback::Opencode => {
                    if let Some((model, input)) =
                        opencode::probe(preferred_local.as_deref(), input, abbreviated).await
                    {
                        return Ok(Selection {
                            helper: Helper::Local(model),
                            input,
                        });
                    }
                    continue;
                }
                Fallback::Codex => ModelFamily::Terra,
                Fallback::Agy => ModelFamily::Hydrogen,
                Fallback::Helium => ModelFamily::Helium,
            };
            if !self.grant.vendors.contains(&family.provider()) {
                return Err("withdrawn");
            }
            let seat = match qualified_helper(
                self.state,
                self.db,
                session.clone(),
                own.as_ref(),
                choice,
                family,
                self.grant.max_microfuel,
            )
            .await
            {
                Ok(seat) => seat,
                // A later missing subscription cannot make an earlier
                // rejected price look like a wait for a free login.
                Err(reason) if retryable(reason) => {
                    deferred.push(family.provider());
                    let reason = match (family, reason) {
                        (ModelFamily::Helium, "price") => "helium-price",
                        _ => reason,
                    };
                    blocked = deferral(blocked, reason);
                    continue;
                }
                Err(_) => continue,
            };
            let quoted = affordable(input, abbreviated, self.grant.max_microfuel, |part| {
                estimate(&self.path, &seat.3.reference, part)
            })
            .await;
            match quoted {
                Ok(input) => {
                    return Ok(Selection {
                        helper: Helper::Subscription(Box::new(seat)),
                        input,
                    });
                }
                Err(reason) => blocked = deferral(blocked, reason),
            }
            let _ = self.state.release_lease(seat.2.token).await;
        }
        if blocked == automatic::QUOTE_EXCEEDED
            && readers(&self.state.accounts().await, own.as_ref())
                .iter()
                .any(|account| capacity_may_return(account, self.state.host_id(), &deferred))
        {
            // No signed price for the temporarily unavailable destination.
            return Err(automatic::QUOTE_UNAVAILABLE);
        }
        Err(blocked)
    }

    pub(super) async fn dispatch(
        &self,
        selected: Selection<'_>,
        record: &DigestSource,
        lineage: (u64, u64),
        preview: (&str, &str),
    ) -> Result<Receipt, &'static str> {
        let Selection { helper, input } = selected;
        let (generation, prev) = lineage;
        let verify = self.verify_context(record, generation, prev);
        let reads = self.state.chapter_reads();
        match helper {
            Helper::Subscription(seat) => {
                let (route, account, lease, headroom) = *seat;
                let payer = headroom.meter.identity.key.clone();
                let reference = headroom.reference.clone();
                // The live client can take seconds to initialize. Recheck
                // the source, payer and current grant after it is ready.
                let reserve = async {
                    verify.await?;
                    self.prepare_reservation(
                        &route,
                        &account,
                        lease.token,
                        generation,
                        prev,
                        headroom,
                    )
                    .await
                };
                let result = reads
                    .call_subscription(
                        record,
                        prev,
                        preview,
                        reserve,
                        self.subscription(&account, &route, payer, input),
                    )
                    .await;
                let _ = self.state.release_lease(lease.token).await;
                Ok(Receipt {
                    attempt: result?,
                    charge: Charge::Subscription(reference),
                })
            }
            Helper::Flash(route) => {
                let send = route.write(input)?;
                verify.await?;
                let (attempt, paid) = reads
                    .call_digest(
                        record,
                        prev,
                        preview,
                        self.reserve_helper(Fallback::FlashZdr, Fallback::FLASH, lineage),
                        || send,
                    )
                    .await?;
                Ok(Receipt {
                    attempt,
                    charge: Charge::Router(paid),
                })
            }
            Helper::Local(model) => {
                // Discovery can outlive the grant. Avoid another model probe
                // if it changed, without repeating the Trail context read.
                self.check_local_approval().await?;
                let reader = self.state.clone();
                let preferred = crate::blocking::run(move || crate::settings::local_model(&reader))
                    .await
                    .ok()
                    .flatten();
                let name = format!("ollama:{}", model.id);
                let prepared = opencode::prepare(
                    preferred.as_deref(),
                    &model,
                    self.grant.max_microfuel,
                    input,
                )
                .await?;
                // Recheck source and permission after all model discovery.
                // A refusal here cannot select another helper.
                verify.await?;
                let attempt = reads
                    .call_digest(
                        record,
                        prev,
                        preview,
                        self.reserve_helper(Fallback::Opencode, &name, lineage),
                        || prepared.run(),
                    )
                    .await?;
                Ok(Receipt {
                    attempt,
                    charge: Charge::Local,
                })
            }
        }
    }

    async fn check_local_approval(&self) -> Result<(), &'static str> {
        let db = self.db.clone();
        let approval = self.approval.clone();
        crate::blocking::run(move || {
            db.with_summary_approval(&approval, DaemonState::now_secs(), || ())
        })
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or("withdrawn")
    }

    async fn reserve_helper(
        &self,
        destination: Fallback,
        model: &str,
        lineage: (u64, u64),
    ) -> Result<Reserved, &'static str> {
        let approval = self.approval.clone();
        if !self.fallbacks().contains(&destination) || !self.can_share() {
            return Err("withdrawn");
        }
        let history = history_op(&self.history, Ok).await?;
        if !automatic::current(self.state, &approval).await {
            return Err("withdrawn");
        }
        let model = model.to_owned();
        let state = self.state.clone();
        let db = self.db.clone();
        let grant = self.grant.clone();
        crate::blocking::run(move || {
            let now = DaemonState::now_secs();
            let quote = db.summary_capacity(&approval.job.host, now)?;
            db.reserve_summary(
                (&approval, &grant),
                lineage,
                (&model, "low"),
                quote,
                now,
                |host, session| {
                    let Some(history) = history.hold_summary_source(host, session)? else {
                        return Ok(None);
                    };
                    Ok(state
                        .hold_summary_sharing(&approval.job.record)
                        .map(|sharing| (history, sharing)))
                },
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("budget")
    }
}

// Subscription clients have no dollar-limit flag. Count one token for
// every byte of the complete serialized input, allow another 2,048 tokens
// for client framing and use the local helper's output allowance. This is
// an estimate. Settlement always uses the client's actual counts.
fn estimated_usage(input: &Input<'_>) -> Option<Usage> {
    let prompt = digest::prompt(input).ok()?;
    Some(Usage {
        input_tokens: (prompt.len() as u64).checked_add(2048)?,
        output_tokens: opencode::OUTPUT,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_creation: None,
    })
}

// An absent subscription can be skipped. An enrolled account that is
// temporarily busy can still qualify when its capacity returns.
fn retryable(reason: &str) -> bool {
    matches!(
        reason,
        "capacity"
            | "credits"
            | "model"
            | "meter"
            | "price"
            | "helium-price"
            | "agy-plan"
            | "agy-profile"
            | "agy-extensions"
            | automatic::QUOTE_UNAVAILABLE
    )
}

// Every attempted estimate must be conclusive before publishing a limit
// notice. A missed quote is still unknown after a different helper quotes.
// Paid credits take the place of "capacity", which is less exact.
fn deferral(previous: &'static str, next: &'static str) -> &'static str {
    use automatic::{QUOTE_EXCEEDED, QUOTE_UNAVAILABLE};
    match (previous, next) {
        ("helium-price", _) | (_, "helium-price") => "helium-price",
        ("price", _) | (_, "price") => "price",
        (QUOTE_UNAVAILABLE, _) | (_, QUOTE_UNAVAILABLE) => QUOTE_UNAVAILABLE,
        (QUOTE_EXCEEDED, _) | (_, QUOTE_EXCEEDED) => QUOTE_EXCEEDED,
        ("meter", _) | (_, "meter") => "meter",
        ("credits", _) | (_, "credits") => "credits",
        ("agy-extensions", _) | (_, "agy-extensions") => "agy-extensions",
        ("agy-profile", _) | (_, "agy-profile") => "agy-profile",
        ("agy-plan", _) | (_, "agy-plan") => "agy-plan",
        (_, "capacity") => "capacity",
        _ => previous,
    }
}

// Why no login of one client can write. The order of the skipped logins doesn't matter.
pub(super) fn why_blocked(blocked: &'static str, skips: &[Skip]) -> &'static str {
    skips.iter().fold(blocked, |reason, skip| match skip {
        Skip::Credits => deferral(reason, "credits"),
        Skip::AgyProfile => deferral(reason, "agy-profile"),
        Skip::AgyExtensions => deferral(reason, "agy-extensions"),
        Skip::Other => reason,
    })
}

pub(super) fn capacity_may_return(
    account: &AccountRecord,
    host: &vapor_proto::HostId,
    waiting: &[ProviderKind],
) -> bool {
    waiting.contains(&account.provider)
        && matches!(
            account.readiness,
            AccountReadiness::Ready | AccountReadiness::Limited { .. }
        )
        && !vapor_core::ranking::operator_hold(&account.readiness)
        && crate::trail::local_enrollment(account, host)
}

// Missing pricing never qualifies. Only an actual above-limit quote can
// trigger a second, local price lookup. Neither lookup sends any text.
async fn affordable<'i, F: std::future::Future<Output = Option<u64>>>(
    input: &'i Input<'i>,
    abbreviated: Option<&'i Input<'i>>,
    cap: u64,
    mut quote: impl FnMut(&'i Input<'i>) -> F,
) -> Result<&'i Input<'i>, &'static str> {
    use automatic::QUOTE_UNAVAILABLE;
    let full = quote(input).await.ok_or(QUOTE_UNAVAILABLE)?;
    if full <= cap {
        return (full > 0).then_some(input).ok_or(QUOTE_UNAVAILABLE);
    }
    let smaller = abbreviated.ok_or(automatic::QUOTE_EXCEEDED)?;
    match quote(smaller).await {
        Some(0) | None => Err(QUOTE_UNAVAILABLE),
        Some(cost) if cost > cap => Err(automatic::QUOTE_EXCEEDED),
        Some(_) => Ok(smaller),
    }
}

async fn estimate(path: &Path, reference: &pricing::Reference, input: &Input<'_>) -> Option<u64> {
    let usage = estimated_usage(input)?;
    reference
        .price(path, &usage)
        .await
        .map(|(cost, _)| cost)
        .filter(|&n| n > 0)
}

pub(super) async fn preflight(
    account: &AccountRecord,
    route: &ModelRoute,
    max: u64,
) -> Result<(), Skip> {
    // A pre-input handshake may launch a client. Never hold the pool or
    // history locks while probing it and never probe a leased subscription.
    if account.active_sessions != 0 || account.provider != route.provider {
        return Err(Skip::Other);
    }
    let account = account.clone();
    let route = route.clone();
    crate::blocking::run(move || digest::eligible(&account, &route, max))
        .await
        .unwrap_or(Err(Skip::Other))
}

fn healthy(provider: ProviderKind, usage: &vapor_proto::UsageSnapshot, now: u64) -> bool {
    let safe = |w: &vapor_proto::QuotaWindow, limit| {
        w.used.0 <= limit && w.resets_at_secs.is_some_and(|end| end > now)
    };
    if usage.observed_at_secs > now
        || now - usage.observed_at_secs > 300
        || usage.five_hour.as_ref().is_some_and(|w| !safe(w, 9000))
        || usage.weekly.as_ref().is_none_or(|w| !safe(w, 9500))
    {
        return false;
    }
    match provider {
        ProviderKind::Codex => {
            usage
                .weekly
                .as_ref()
                .is_some_and(|w| w.window_secs == 604_800)
                && usage
                    .five_hour
                    .as_ref()
                    .is_none_or(|w| w.window_secs == 18_000)
        }
        ProviderKind::Antigravity => usage
            .groups
            .iter()
            .any(vapor_providers::antigravity::is_gemini_group),
        ProviderKind::Claude | ProviderKind::Grok => false,
    }
}

// A Gemini quota bar alone cannot distinguish a personal subscription
// from a managed workspace. Require the native usage receipt to identify
// a supported plan, even when the CLI can disable voluntary overage.
fn personal_agy_plan(plan: Option<&str>) -> bool {
    matches!(plan, Some("Google AI Pro" | "Google AI Ultra"))
}

pub(super) fn check_meter(
    account: &AccountRecord,
    meter: &crate::trail::Capacity,
    now: u64,
) -> Result<(), &'static str> {
    if meter.identity.key.is_empty()
        || !account.usage.as_ref().is_some_and(|usage| {
            usage.observed_at_secs == meter.at && healthy(account.provider, usage, now)
        })
    {
        return Err("meter");
    }
    let plan = meter.identity.plan.as_deref();
    if account.provider == ProviderKind::Antigravity && !personal_agy_plan(plan) {
        return Err("agy-plan");
    }
    if plan.is_none_or(str::is_empty) {
        return Err("meter");
    }
    Ok(())
}

// Small automatic calls can use a complete native quota reading while a
// sparse local history is still calibrating. Ignore no applicable meters.
// For Gemini the host alone knows the unique group that funds this model.
pub(super) fn matches_report(
    account: &AccountRecord,
    plan: &str,
    fit: &Value,
    quote: CapacityQuote,
    max: u64,
    now: u64,
) -> bool {
    let Some(usage) = &account.usage else {
        return false;
    };
    let Some(mut buckets) = current_buckets(fit, plan, quote, now) else {
        return false;
    };
    // AGY reports Gemini and third-party quotas separately. The account's
    // top-level bars are Gemini only. Drop solely the verified, distinct
    // third-party rows. An unknown, stale or mixed meter still blocks use.
    let prefix = match account.provider {
        ProviderKind::Codex => String::new(),
        ProviderKind::Antigravity => {
            let Some(group) = gemini_buckets(usage, &mut buckets) else {
                return false;
            };
            format!("group-{}-", group.name)
        }
        ProviderKind::Claude | ProviderKind::Grok => return false,
    };
    if !healthy(account.provider, usage, now)
        || usage.observed_at_secs != quote.observed_at
        || buckets.len() != 1 + usize::from(usage.five_hour.is_some())
    {
        return false;
    }
    let sparse = fit["fit"] == "unknown"
        && (1..=2_000_000).contains(&max)
        && quote.charged_since <= 2_000_000;
    let required = (max as f64 * 2.0 + quote.charged_since as f64) / 1_000_000.0;
    let matches = |name: &str, window: &vapor_proto::QuotaWindow| {
        buckets.iter().any(|b| {
            b["bucket"] == name
                && b["provider"] == vapor_providers::trail::provider(account.provider)
                && (b["fit"] == "yes"
                    || (sparse && b["fit"] == "unknown" && enough_fuel(b, required)))
                && b["historical_plan"] == false
                && b["conflicting_plan"] == false
                && (b["model_scope"] == "shared"
                    || (account.provider == ProviderKind::Antigravity
                        && b["model_scope"] == "unknown"))
                && b["used_percent"].as_f64() == Some(f64::from(window.used.0) / 100.0)
                && b["resets_at"].as_u64() == window.resets_at_secs
        })
    };
    let pair = |prefix: &str,
                primary: &Option<vapor_proto::QuotaWindow>,
                weekly: &Option<vapor_proto::QuotaWindow>| {
        primary
            .as_ref()
            .is_none_or(|w| matches(&format!("{prefix}primary"), w))
            && weekly
                .as_ref()
                .is_some_and(|w| matches(&format!("{prefix}weekly"), w))
    };
    (fit["fit"] == "yes" || sparse) && pair(&prefix, &usage.five_hour, &usage.weekly)
}

fn gemini_buckets<'a>(
    usage: &'a vapor_proto::UsageSnapshot,
    rows: &mut Vec<&Value>,
) -> Option<&'a vapor_proto::QuotaGroup> {
    use vapor_providers::antigravity::{is_gemini_group, is_third_party_group};
    let group = usage.groups.iter().find(|g| is_gemini_group(g))?;
    if group.five_hour != usage.five_hour
        || group.weekly != usage.weekly
        || group.five_hour.is_none()
    {
        return None;
    }
    if usage.groups.len() == 1 {
        return Some(group);
    }
    let other = usage.groups.iter().find(|g| is_third_party_group(g))?;
    if usage.groups.len() != 2
        || other.models.iter().any(|model| {
            let name = model.to_ascii_lowercase();
            name.contains("gemini") || name.contains("hydrogen") || name.contains("helium")
        })
    {
        return None;
    }
    for (name, window) in [("primary", &other.five_hour), ("weekly", &other.weekly)] {
        let Some(w) = window else {
            continue;
        };
        let bucket = format!("group-{}-{name}", other.name);
        if let Some(i) = rows.iter().position(|b| b["bucket"] == bucket) {
            let b = rows.remove(i);
            if b["provider"] != "google"
                || b["conflicting_plan"] != false
                || b["model_scope"] != "unknown"
                || b["resets_at"].as_u64() != w.resets_at_secs
                || b["used_percent"].as_f64() != Some(f64::from(w.used.0) / 100.0)
            {
                return None;
            }
        }
    }
    Some(group)
}

// Only a verified shared owner can use setup's implicit folder. Do
// not change the enrollment or redirect an explicit or private profile.
pub(super) fn shared_profile(home: &Path, account: &AccountRecord) -> Option<PathBuf> {
    if !home.is_absolute()
        || account.provider != ProviderKind::Antigravity
        || account.has_agy_profile()
    {
        return None;
    }
    let home = home.canonicalize().ok()?;
    let parent = home.join(".gemini");
    let native = parent.join("antigravity-cli");
    for path in [&parent, &native] {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_dir() || !vapor_os::private_file::trusted_config(&meta, false) {
            return None;
        }
    }
    if let Some(path) = account.config_dir.as_deref() {
        let path = Path::new(path);
        if !path.is_absolute()
            || !path.symlink_metadata().ok()?.is_dir()
            || path.canonicalize().ok()? != native
        {
            return None;
        }
    }
    Some(native)
}

pub(super) async fn confirm(
    account: &AccountRecord,
    route: &ModelRoute,
) -> Option<crate::trail::Identity> {
    let bin = route.program.to_str()?;
    let now = DaemonState::now_secs();
    let (usage, identity) = match account.provider {
        ProviderKind::Codex => {
            let profile = PathBuf::from(account.config_dir.as_deref()?);
            let bin = bin.to_owned();
            let reading = crate::blocking::run(move || {
                vapor_providers::codex_rpc::probe_codex_summary_usage(&bin, &profile, now)
            })
            .await
            .ok()?
            .ok()?;
            if !reading.verified_chatgpt
                || !reading.ordinary_usage_allowed
                || reading.rate_limit_reached
            {
                return None;
            }
            let identity = crate::trail::codex_identity(&reading)?;
            (reading.usage, identity)
        }
        ProviderKind::Antigravity => {
            let home = PathBuf::from(std::env::var_os("HOME")?)
                .canonicalize()
                .ok()?;
            let profile = shared_profile(&home, account)?;
            let stamp = crate::agy_login::SignInStamp::read(&home);
            let mut cmd = tokio::process::Command::new(bin);
            cmd.current_dir(&home)
                .env_clear()
                .envs(vapor_providers::proxy::client().ok()?)
                .env("HOME", &home)
                .env("PATH", "/usr/bin:/bin")
                .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
                .env("BROWSER", "/usr/bin/false")
                .args(["usage", "--json"]);
            let bytes = revisions::pipe(cmd, None, 256 * 1024).await?;
            let raw = std::str::from_utf8(&bytes).ok()?;
            let (usage, report) =
                vapor_providers::antigravity::parse_agy_usage_report(raw, now).ok()?;
            let identity = if crate::agy_login::anonymous_usage(&report) {
                // An earlier display label is never enough to send text.
                // Ask for a new authenticated quota frame with no prompt.
                stamp?;
                crate::agy_login::observe_meter(bin, &home)
                    .await?
                    .meter_identity(&usage)?
            } else {
                crate::trail::agy_identity(&report)?
            };
            if stamp != crate::agy_login::SignInStamp::read(&home)
                || profile != shared_profile(&home, account)?
            {
                return None;
            }
            (usage, identity)
        }
        ProviderKind::Claude | ProviderKind::Grok => return None,
    };
    let previous = account.usage.as_ref()?;
    if !healthy(account.provider, &usage, now)
        || (account.provider == ProviderKind::Antigravity
            && !personal_agy_plan(identity.plan.as_deref()))
        || usage.five_hour != previous.five_hour
        || usage.weekly != previous.weekly
        || usage.groups != previous.groups
    {
        return None;
    }
    Some(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

    #[test]
    fn quota_or_unconfirmed_account_tiers_cannot_authorize_automatic_credits() {
        for receipt in [
            None,
            Some(""),
            Some("free"),
            Some("pro"),
            Some("ultra"),
            Some("Google AI Ultra for Business"),
            Some("Workspace"),
            Some("API key"),
        ] {
            assert!(!personal_agy_plan(receipt));
        }
        for receipt in ["Google AI Pro", "Google AI Ultra"] {
            assert!(personal_agy_plan(Some(receipt)));
        }
    }

    #[test]
    fn admission_counts_the_instruction_complete_json_and_both_chapters() {
        let mut input = Input {
            turn: 2,
            previous_chapter: "Before",
            current_chapter: "After",
            request: "Why?",
            response: "An answer.",
        };
        let usage = estimated_usage(&input).unwrap();
        assert_eq!(
            usage.input_tokens,
            digest::prompt(&input).unwrap().len() as u64 + 2048
        );
        assert_eq!(usage.output_tokens, 1536);
        let docs = "x".repeat(8192);
        input.current_chapter = &docs;
        assert_eq!(
            estimated_usage(&input).unwrap().input_tokens,
            usage.input_tokens + 8187
        );
        input.request = "";
        assert!(estimated_usage(&input).is_none());
    }

    #[tokio::test]
    async fn a_second_price_uses_the_bounded_excerpt_and_never_replaces_the_local_preview() {
        let request = format!(
            "Can you review {} and tell me what changed?",
            "海".repeat(1800)
        );
        let response = format!("Updated {} and verified the build.", "🍃".repeat(3000));
        let captions = (1..=32)
            .map(|n| format!("[Attached image: S{n:02} {}]", "図".repeat(180)))
            .collect::<Vec<_>>()
            .join("\n");
        let (long_q, long_a) = model_text(&request, &response, &captions, 2_000_000);
        let (short_q, short_a) = excerpt_text(&request, &response, &captions, SHORT_INPUT_BYTES);
        let complete = Input {
            turn: 7,
            previous_chapter: "First topic",
            current_chapter: "Second topic",
            request: &long_q,
            response: &long_a,
        };
        let small = Input {
            request: &short_q,
            response: &short_a,
            ..complete
        };
        let mut quoted = Vec::new();
        let selected = affordable(&complete, Some(&small), 2_000_000, |part| {
            let usage = estimated_usage(part).unwrap();
            quoted.push(usage.input_tokens);
            // A deterministic estimate in microfuel. Only the short excerpt fits.
            std::future::ready(Some(usage.input_tokens * 100 + usage.output_tokens * 500))
        })
        .await
        .unwrap();
        assert_eq!(quoted.len(), 2);
        assert!(quoted[0] > quoted[1]);
        assert!(std::ptr::eq(selected, &small));
        assert_eq!(selected.turn, complete.turn);
        assert_eq!(selected.previous_chapter, complete.previous_chapter);
        assert_eq!(selected.current_chapter, complete.current_chapter);
        assert!(selected.request.starts_with("Can you review "));
        assert!(selected.request.ends_with("what changed?"));
        assert!(selected.request.contains("[… middle omitted …]"));
        assert!(selected.response.contains("[… middle omitted …]"));
        assert!(selected.response.contains("verified the build."));
        assert!(selected.response.len() + selected.request.len() <= SHORT_INPUT_BYTES);
        for n in 1..=32 {
            assert!(selected.response.contains(&format!("S{n:02}")));
        }
        let preview = local_preview("claude:sample", response.clone(), captions.clone());
        assert!(preview.contains(&response) && preview.contains(&captions));
    }

    #[test]
    fn local_backup_alone_can_fit_a_structured_response_without_losing_the_question() {
        let request = "Explain the data";
        let response = format!("{}Continue?", "[\"a\",\"b\",\"c\"],\n".repeat(900));
        let (prompt, answer) = model_text(request, &response, "", 2_000_000);
        let bytes = prompt.len() + answer.len();
        let backup =
            |helpers: &[Fallback], bytes| backup_excerpt(helpers, bytes, request, &response, "");
        assert!(backup(&[], bytes).is_none());
        assert!(backup(&[Fallback::Opencode], SHORT_INPUT_BYTES).is_none());
        let shorter = backup(&[Fallback::Opencode], bytes).expect("missing local excerpt");
        assert_eq!(shorter, model_text(request, &response, "", 1_000_000));
        assert_eq!(shorter.0, request);
        assert!(shorter.1.starts_with("[\"a\",\"b\",\"c\"]"));
        assert!(shorter.1.contains("[… middle omitted …]"));
        assert!(shorter.1.ends_with("Continue?"));
    }

    #[tokio::test]
    async fn missing_cost_does_not_trigger_a_second_quote_and_both_sizes_obey_the_same_limit() {
        let original = Input {
            turn: 1,
            previous_chapter: "",
            current_chapter: "",
            request: "Review the full change",
            response: "Tested",
        };
        let compact = Input {
            request: "Review",
            ..original
        };
        for (first, second, expected) in [
            (Some(2), None, Some(&original)),
            (Some(3), Some(1), Some(&compact)),
            (Some(3), Some(3), None),
            (Some(3), None, None),
            (Some(3), Some(0), None),
            (None, Some(1), None),
            (Some(0), Some(1), None),
        ] {
            let mut quotes = Vec::new();
            let selected = affordable(&original, Some(&compact), 2, |part| {
                quotes.push(part.request);
                std::future::ready(if quotes.len() == 1 { first } else { second })
            })
            .await;
            if let Err(reason) = selected {
                if second == Some(3) {
                    assert_eq!(reason, automatic::QUOTE_EXCEEDED);
                    assert!(matches!(
                        summary_failure(reason),
                        Some(SummaryResult::EstimateLimit)
                    ));
                } else {
                    assert_eq!(reason, automatic::QUOTE_UNAVAILABLE);
                    assert!(matches!(
                        summary_failure(reason),
                        Some(SummaryResult::EstimateMissing)
                    ));
                }
            }
            assert_eq!(
                selected.ok().map(|p| p.request),
                expected.map(|p| p.request)
            );
            if first == Some(3) {
                assert_eq!(quotes, [original.request, compact.request]);
            } else {
                assert_eq!(quotes, [original.request]);
            }
        }
        assert_eq!(
            affordable(&original, None, 2, |_| std::future::ready(Some(3)))
                .await
                .err(),
            Some(automatic::QUOTE_EXCEEDED)
        );
        assert!(summary_failure("budget").is_none());
    }

    #[test]
    fn one_missing_price_keeps_both_helper_orders_retryable() {
        assert!(retryable("helium-price"));
        assert!(matches!(
            summary_failure("helium-price"),
            Some(SummaryResult::HeliumPrice)
        ));
        for other in ["price", "capacity", "model", "credits", "login", "agy-plan"] {
            assert_eq!(deferral(other, "helium-price"), "helium-price");
            assert_eq!(deferral("helium-price", other), "helium-price");
        }
        use automatic::{QUOTE_EXCEEDED, QUOTE_UNAVAILABLE};

        for other in [QUOTE_EXCEEDED, "capacity", "model"] {
            assert_eq!(deferral("price", other), "price");
            assert_eq!(deferral(other, "price"), "price");
            for attempts in [[QUOTE_UNAVAILABLE, other], [other, QUOTE_UNAVAILABLE]] {
                let result = attempts.into_iter().fold("capacity", deferral);
                assert_eq!(result, QUOTE_UNAVAILABLE);
            }
        }
        for prior in ["unqualified", "capacity", "model", QUOTE_EXCEEDED] {
            assert_eq!(deferral(prior, QUOTE_EXCEEDED), QUOTE_EXCEEDED);
        }
    }

    #[test]
    fn antigravity_diagnostics_keep_the_turn_retryable_and_respect_missing_costs() {
        for (skip, reason) in [
            (Skip::AgyProfile, "agy-profile"),
            (Skip::AgyExtensions, "agy-extensions"),
        ] {
            for skips in [[skip, Skip::Other], [Skip::Other, skip]] {
                assert_eq!(why_blocked("capacity", &skips), reason);
                assert_eq!(why_blocked("meter", &skips), "meter");
            }
        }
        for reason in ["agy-profile", "agy-extensions", "agy-plan"] {
            assert_eq!(deferral("price", reason), "price");
            assert_eq!(
                deferral(reason, automatic::QUOTE_UNAVAILABLE),
                automatic::QUOTE_UNAVAILABLE
            );
            assert_eq!(deferral("capacity", reason), reason);
            assert!(retryable(reason));
            assert!(summary_failure(reason).is_some());
        }
    }

    #[test]
    fn paid_credits_replace_only_a_wait_for_capacity() {
        use automatic::{QUOTE_EXCEEDED, QUOTE_UNAVAILABLE};

        let named = |reason| match reason {
            "capacity" => "credits",
            other => other,
        };
        for other in [
            "unqualified",
            "login",
            "model",
            "capacity",
            "meter",
            "price",
            QUOTE_UNAVAILABLE,
            QUOTE_EXCEEDED,
        ] {
            assert_eq!(
                deferral(other, "credits"),
                named(deferral(other, "capacity"))
            );
            assert_eq!(
                deferral("credits", other),
                named(deferral("capacity", other))
            );
        }
        for skips in [[Skip::Credits, Skip::Other], [Skip::Other, Skip::Credits]] {
            assert_eq!(why_blocked("capacity", &skips), "credits");
            assert_eq!(why_blocked("meter", &skips), "meter");
        }
        assert_eq!(why_blocked("capacity", &[Skip::Other]), "capacity");
        assert!(retryable("credits"));
        assert!(matches!(
            summary_failure("credits"),
            Some(SummaryResult::Credits)
        ));
    }

    #[test]
    fn a_busy_authorized_helper_defers_the_status_while_a_signed_out_profile_does_not() {
        let host = vapor_proto::HostId("local-host".into());
        let waiting = [ProviderKind::Claude];
        let retry = |a: &AccountRecord| capacity_may_return(a, &host, &waiting);
        let mut busy = account(AccountReadiness::Ready);
        busy.active_sessions = 1;
        assert!(retry(&busy));
        assert!(retry(&account(AccountReadiness::Limited {
            resets_at_secs: Some(10),
            reason: "quota".into()
        })));
        assert!(!retry(&account(AccountReadiness::SignedOut)));
        assert!(!retry(&account(vapor_core::ranking::hold_readiness(
            "Paused".into(),
            None
        ))));
        assert!(!capacity_may_return(&busy, &host, &[ProviderKind::Codex]));
        busy.pinned_host = Some(vapor_proto::HostId("another-host".into()));
        assert!(!retry(&busy));
    }

    /// The reason that the setting shows when nobody can write. Someone has only a Claude login,
    /// and lets Codex and Antigravity write too. That answer adds no login, so the reason stays
    /// what it was. Only a login that is there can be busy, and worth another try each minute.
    #[tokio::test]
    async fn second_look_a_client_without_a_login_does_not_hide_that_claude_is_signed_out() {
        use vapor_events::{Append, Class, EventType, Subject, Timestamp, Trust};
        use vapor_store::summaries::automatic::Settings;

        async fn reason(readers: &[Fallback], logins: &[&AccountRecord]) -> &'static str {
            const HOST: &str = "fixture";
            const NATIVE: &str = "11111111-1111-1111-1111-111111111111";
            let home = tempfile::tempdir().unwrap();
            let pool = home.path().join("pool.json");
            let state = DaemonState::new(Default::default(), Some(pool), None)
                .with_host_id(vapor_proto::HostId(HOST.into()))
                .with_home_dir(home.path().to_owned());
            for login in logins {
                state.upsert_account((*login).clone()).await.unwrap();
            }

            let db = state.vapor_store().unwrap();
            let settings = Settings {
                source: "all",
                daily: 20,
                turn: 2,
                choice: Choice::default(),
                expected_revision: Some(0),
            };
            db.configure_summary_destinations(HOST, settings, Some(readers), 10)
                .unwrap();
            // The session runs on the first login.
            let task: vapor_proto::TaskRecord = serde_json::from_value(json!({
                "id": "task", "prompt": "", "title": "", "provider": "claude",
                "account_id": logins[0].id,
                "cwd": "/fixture", "project": "fixture", "rex_session": "",
                "session_id": "wrapper", "host_id": HOST, "state": "idle", "headline": "",
                "created_at_secs": 11, "updated_at_secs": 12,
                "facets": {vapor_proto::NATIVE_SESSION_FACET: {"provider": "claude", "id": NATIVE}}
            }))
            .unwrap();
            db.upsert_task(&task).unwrap();
            state.hold_tasks().upsert(task);
            db.append_event(&Append {
                id: None,
                source: "test".into(),
                event_type: EventType::parse("session.updated").unwrap(),
                class: Class::State,
                time: Timestamp::from_secs(12),
                received: Timestamp::from_secs(12),
                host: HOST.into(),
                subject: Subject::parse("session/task").unwrap(),
                refs: Default::default(),
                cause: None,
                depth: 0,
                trust: Trust::Internal,
                data: json!({}),
            })
            .unwrap();

            let session = crate::trail::trail_session_id("claude", NATIVE).unwrap();
            let approval = Approval {
                job: db.next_summary(HOST, 13).unwrap().expect("a queued turn"),
                binding: db.task_chapter_binding(HOST, "task").unwrap().unwrap(),
                session: session.clone(),
            };
            let grant = vapor_store::summaries::digest::request(&json!({
                "session_id": session,
                "exchange_id": format!("e_{}", "b".repeat(24)),
                "source_revision": "c".repeat(64),
                "vendors": approval.job.policy.vendors(),
                "retain": "local_summaries",
                "context": "session_chapter_summaries",
                "max_microfuel": 2_000_000,
            }))
            .unwrap();
            let job = Job {
                state: &state,
                db: &db,
                approval,
                grant,
                path: home.path().join("no-trail"),
                history: home.path().join("no-history"),
                host: HOST.into(),
            };
            let input = Input {
                turn: 1,
                previous_chapter: "",
                current_chapter: "",
                request: "Why?",
                response: "An answer.",
            };
            if readers.contains(&Fallback::FlashZdr) {
                assert_eq!(job.can_share(), !logins[0].is_separate());
                let permit = || state.hold_summary_sharing(&job.approval.job.record);
                if !logins[0].is_separate() {
                    let guard = permit().unwrap();
                    assert!(state.ledger().try_write().is_err());
                    drop(guard);
                    let writer = state.ledger().try_write().unwrap();
                    assert!(permit().is_none());
                    drop(writer);
                    let tasks = state.hold_tasks();
                    assert!(permit().is_none());
                    drop(tasks);
                }
                assert!(state.hold_summary_sharing("gone").is_none());
                state
                    .set_sharing(&logins[0].id, vapor_proto::Sharing::Separate)
                    .await
                    .unwrap();
                // Discovery finished before the change. The transaction has
                // to ask again after it obtains the store lock.
                assert!(permit().is_none());
                let result = db
                    .reserve_summary(
                        (&job.approval, &job.grant),
                        (1, 0),
                        (Fallback::FLASH, "low"),
                        db.summary_capacity(HOST, 13).unwrap(),
                        13,
                        |_, _| Ok(permit()),
                    )
                    .unwrap();
                assert!(matches!(result, Reserved::Refused("withdrawn")));
                assert!(!db.attempted_summary(HOST, &job.grant, 1, 0).unwrap());
                for (helper, name) in [
                    (Fallback::FlashZdr, Fallback::FLASH),
                    (Fallback::Opencode, "ollama:test"),
                ] {
                    assert!(matches!(
                        job.reserve_helper(helper, name, (1, 0)).await,
                        Err("withdrawn")
                    ));
                }
            }
            job.choose(SessionId(HOST.into()), &input, None)
                .await
                .err()
                .expect("nobody can write")
        }

        let signed_out = account(AccountReadiness::SignedOut);
        let paused = account(vapor_core::ranking::hold_readiness("Paused".into(), None));
        let codex = |readiness| AccountRecord {
            id: vapor_proto::AccountId("codex:fixture".into()),
            provider: ProviderKind::Codex,
            ..account(readiness)
        };
        // What was said on a separate login goes to no other one, and it reads nothing of them.
        let separate = |mut login: AccountRecord| {
            login.set_sharing(vapor_proto::Sharing::Separate);
            login
        };
        let work = separate(signed_out.clone());
        let codex_work = separate(codex(AccountReadiness::Ready));
        let more = &Fallback::SESSION_WRITERS;
        assert_eq!(
            reason(&[Fallback::Opencode, Fallback::FlashZdr], &[&work]).await,
            "login"
        );
        let _ = reason(&[Fallback::Opencode, Fallback::FlashZdr], &[&signed_out]).await;
        let found = [
            ("Claude", reason(&[], &[&signed_out]).await),
            ("Claude, paused", reason(&[], &[&paused]).await),
            ("all", reason(more, &[&signed_out]).await),
            ("all, paused", reason(more, &[&paused]).await),
            (
                "all, Codex signed out",
                reason(more, &[&signed_out, &codex(AccountReadiness::SignedOut)]).await,
            ),
            (
                "all, Codex busy",
                reason(more, &[&signed_out, &codex(AccountReadiness::Ready)]).await,
            ),
            (
                "Claude is separate",
                reason(more, &[&work, &codex(AccountReadiness::Ready)]).await,
            ),
            (
                "Codex is separate",
                reason(more, &[&signed_out, &codex_work]).await,
            ),
        ];
        assert_eq!(
            found,
            [
                ("Claude", "login"),
                ("Claude, paused", "unqualified"),
                ("all", "login"),
                ("all, paused", "unqualified"),
                ("all, Codex signed out", "login"),
                ("all, Codex busy", "capacity"),
                ("Claude is separate", "login"),
                ("Codex is separate", "login"),
            ]
        );
    }

    const NOW: u64 = 1_800_000_000;
    const QUOTE: CapacityQuote = CapacityQuote {
        observed_at: NOW,
        charged_since: 0,
    };

    fn window(seconds: u64) -> QuotaWindow {
        QuotaWindow {
            used: BasisPoints(2050),
            resets_at_secs: Some(NOW + seconds),
            window_secs: seconds,
        }
    }

    fn fixture(provider: ProviderKind, primary: bool) -> (AccountRecord, Value) {
        let mut a = account(AccountReadiness::Ready);
        let week = window(604_800);
        let mut usage = UsageSnapshot {
            observed_at_secs: NOW,
            five_hour: primary.then(|| window(18_000)),
            weekly: Some(week.clone()),
            groups: vec![],
            earned_reset_available: false,
        };
        let agy = provider == ProviderKind::Antigravity;
        if agy {
            usage.groups.push(QuotaGroup {
                name: "gemini".into(),
                five_hour: usage.five_hour.clone(),
                weekly: usage.weekly.clone(),
                models: vec!["gemini-4-hydrogen".into()],
            });
        }
        let bucket = |name: &str, w: &QuotaWindow| {
            json!({
                "provider":vapor_providers::trail::provider(provider),
                "plan":if agy{"Google AI Pro"}else{"pro"},
                "bucket":if agy{format!("group-gemini-{name}")}else{name.to_owned()},
                "model_scope":if agy{"unknown"}else{"shared"},
                "used_percent":20.5,"resets_at":w.resets_at_secs,"historical_plan":false,
                "conflicting_plan":false,"observed_at":NOW,"fit":"unknown","stale":false,
                "fuel_range_at_observation":null,"validation":{"held_out":0}
            })
        };
        let mut meters = vec![bucket("weekly", &week)];
        if let Some(w) = &usage.five_hour {
            meters.push(bucket("primary", w));
        }
        a.provider = provider;
        a.usage = Some(usage);
        (
            a,
            json!({"has_reference_price":true,"fit":"unknown","conflicting_observations":0,"buckets":meters}),
        )
    }

    #[cfg(unix)]
    #[test]
    fn default_shared_profile_only_fills_an_omitted_native_folder() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let native = home.join(".gemini/antigravity-cli");
        let (mut row, _) = fixture(ProviderKind::Antigravity, true);
        row.config_dir = None;
        assert!(shared_profile(&home, &row).is_none());
        std::fs::create_dir_all(&native).unwrap();
        assert_eq!(shared_profile(&home, &row).as_ref(), Some(&native));
        assert_eq!(row.config_dir, None);
        row.config_dir = Some(native.to_string_lossy().into_owned());
        assert_eq!(shared_profile(&home, &row).as_ref(), Some(&native));
        row.config_dir = Some(home.to_string_lossy().into_owned());
        assert!(shared_profile(&home, &row).is_none());
        row.config_dir = Some(String::new());
        assert!(shared_profile(&home, &row).is_none());
        row.config_dir = None;
        row.provider = ProviderKind::Codex;
        assert!(shared_profile(&home, &row).is_none());
        row.provider = ProviderKind::Antigravity;
        let alias = home.join("other");
        std::fs::rename(&native, &alias).unwrap();
        symlink(&alias, &native).unwrap();
        assert!(shared_profile(&home, &row).is_none());
    }

    #[test]
    fn a_plan_diagnostic_requires_the_same_current_native_usage_and_login() {
        let (a, _) = fixture(ProviderKind::Antigravity, true);
        let mut receipt = crate::trail::Capacity {
            identity: crate::trail::Identity {
                key: "account".into(),
                plan: None,
            },
            at: NOW,
            revision: 1,
            windows: None,
            idle: vec![],
        };
        for plan in [
            None,
            Some("Workspace"),
            Some("Google AI Pro"),
            Some("Google AI Ultra"),
        ] {
            receipt.identity.plan = plan.map(str::to_owned);
            let expected = if personal_agy_plan(plan) {
                Ok(())
            } else {
                Err("agy-plan")
            };
            assert_eq!(check_meter(&a, &receipt, NOW), expected);
            assert_eq!(check_meter(&a, &receipt, NOW + 301), Err("meter"));
            receipt.at -= 1;
            assert_eq!(check_meter(&a, &receipt, NOW), Err("meter"));
            receipt.at += 1;
        }
        receipt.identity.key.clear();
        assert_eq!(check_meter(&a, &receipt, NOW), Err("meter"));
    }

    #[test]
    fn only_complete_matching_codex_windows_can_back_a_small_estimate() {
        for primary in [true, false] {
            let (a, report) = fixture(ProviderKind::Codex, primary);
            let ok = |r: &Value| matches_report(&a, "pro", r, QUOTE, 2_000_000, NOW + 1);
            assert!(ok(&report));
            assert!(!matches_report(&a, "pro", &report, QUOTE, 2_000_001, NOW));
            assert!(!matches_report(
                &a,
                "pro",
                &report,
                QUOTE,
                2_000_000,
                NOW + 301
            ));
            assert!(!matches_report(
                &a,
                "pro",
                &report,
                CapacityQuote {
                    charged_since: 2_000_001,
                    ..QUOTE
                },
                2_000_000,
                NOW
            ));
            for (key, value) in [
                ("stale", json!(true)),
                ("provider", json!("google")),
                ("plan", json!("promax")),
                ("plan", Value::Null),
                ("bucket", json!("unknown")),
                ("conflicting_plan", json!(true)),
                ("used_percent", json!(20.4)),
                ("observed_at", json!(NOW - 1)),
                ("resets_at", json!(NOW + 1)),
                ("model_scope", json!("unknown")),
                ("fit", json!("no")),
                ("fuel_range_at_observation", json!([3.9, 8.0])),
            ] {
                let mut changed = report.clone();
                changed["buckets"][0][key] = value;
                assert!(!ok(&changed), "{key}");
            }
            let mut missing = report.clone();
            missing["buckets"].as_array_mut().unwrap().pop();
            assert!(!ok(&missing));
            let mut limited = a.clone();
            limited
                .usage
                .as_mut()
                .unwrap()
                .weekly
                .as_mut()
                .unwrap()
                .used = BasisPoints(9501);
            assert!(!matches_report(
                &limited, "pro", &report, QUOTE, 2_000_000, NOW
            ));
            let mut clear = report;
            clear["fit"] = json!("yes");
            for b in clear["buckets"].as_array_mut().unwrap() {
                b["fit"] = json!("yes");
            }
            assert!(matches_report(&a, "pro", &clear, QUOTE, 3_000_000, NOW));
            clear["buckets"][0]["plan"] = json!("promax");
            assert!(!ok(&clear));
        }
    }

    #[test]
    fn a_known_disjoint_meter_does_not_hide_gemini_or_authorize_a_mixed_limit() {
        let (mut a, mut report) = fixture(ProviderKind::Antigravity, true);
        let ok = |a: &AccountRecord, r: &Value| {
            matches_report(a, "Google AI Pro", r, QUOTE, 2_000_000, NOW)
        };
        assert!(ok(&a, &report));
        let mut old = report.clone();
        old["buckets"][0]["plan"] = json!("Google AI Ultra");
        assert!(!ok(&a, &old));
        let group = QuotaGroup {
            name: "3p".into(),
            models: vec!["claude".into()],
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                ..window(604800)
            }),
        };
        a.usage.as_mut().unwrap().groups.push(group);
        let mut other = report["buckets"][0].clone();
        other["bucket"] = json!("group-3p-weekly");
        other["used_percent"] = json!(100.0);
        report["buckets"].as_array_mut().unwrap().push(other);
        assert!(ok(&a, &report));
        let mut conflict = report.clone();
        conflict["buckets"][2]["provider"] = json!("openai");
        assert!(!ok(&a, &conflict));
        conflict = report.clone();
        conflict["buckets"][2]["used_percent"] = json!(99.0);
        assert!(!ok(&a, &conflict));
        a.usage.as_mut().unwrap().groups[1]
            .models
            .push("gemini-4-hydrogen".into());
        assert!(!ok(&a, &report));
        a.usage.as_mut().unwrap().groups[1].name = "unknown".into();
        assert!(!ok(&a, &report));
    }
}
