// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Choose one authorized route before the durable reservation. There is no
//! path from a launch, timeout, parse failure or charge back to selection.
use super::*;
use automatic::opencode;
use vapor_providers::digest::{self, Usage};
use vapor_store::mission_effects::automatic::Fallback;

type Seat = (ModelRoute, AccountRecord, Lease, Headroom);
pub(super) enum Helper {
    Subscription(Box<Seat>),
    Local(opencode::LocalModel),
}

pub(super) struct Receipt {
    pub(super) attempt: Attempt,
    pub(super) model: String,
    pub(super) provider: Option<ProviderKind>,
    pub(super) harness: Option<String>,
}

impl Job<'_> {
    pub(super) fn fallbacks(&self) -> &[Fallback] {
        match &self.authority {
            Authority::Automatic(approval) => &approval.job.policy.fallbacks,
            Authority::Manual(_) => &[],
        }
    }

    // spec[impl helper.vendor-setting] spec[impl helper.no-step-up]
    pub(super) async fn choose(
        &self,
        session: SessionId,
        input: &Input<'_>,
    ) -> Result<Helper, &'static str> {
        let choice = match &self.authority {
            Authority::Automatic(a) => Some(&a.job.policy.choice),
            Authority::Manual(_) => None,
        };
        let mut blocked =
            match qualified(self.state, self.db, &self.grant, session.clone(), choice).await {
                Ok(seat) => return Ok(Helper::Subscription(Box::new(seat))),
                Err(reason) => reason,
            };
        for &destination in self.fallbacks() {
            let Authority::Automatic(approval) = &self.authority else {
                return Err("withdrawn");
            };
            if !automatic::current(self.state, approval).await {
                return Err("withdrawn");
            }
            let family = match destination {
                Fallback::Opencode => {
                    if let Some(model) = opencode::probe().await
                        && model.accepts(input)
                    {
                        return Ok(Helper::Local(model));
                    }
                    continue;
                }
                Fallback::Codex => ModelFamily::Terra,
                Fallback::Agy => ModelFamily::Hydrogen,
            };
            if !self.grant.vendors.contains(&family.provider()) {
                return Err("withdrawn");
            }
            let seat = match qualified_helper(
                self.state,
                self.db,
                session.clone(),
                choice,
                family,
                self.grant.max_microfuel,
            )
            .await
            {
                Ok(seat) => seat,
                Err("capacity") => {
                    blocked = "capacity";
                    continue;
                }
                Err(_) => continue,
            };
            if estimate(&self.path, &seat.0, input)
                .await
                .is_some_and(|n| n <= self.grant.max_microfuel)
            {
                return Ok(Helper::Subscription(Box::new(seat)));
            }
            let _ = self.state.release_lease(seat.2.token).await;
            blocked = "budget";
        }
        Err(blocked)
    }

    pub(super) async fn dispatch(
        &self,
        helper: Helper,
        record: &DigestSource,
        lineage: (u64, u64),
        preview: (&str, &str),
        input: &Input<'_>,
    ) -> Result<Receipt, &'static str> {
        let (generation, prev) = lineage;
        let verified = self.verify_context(record, generation, prev).await;
        let reads = self.state.chapter_reads();
        match helper {
            Helper::Subscription(seat) => {
                let (route, account, lease, headroom) = *seat;
                let payer = headroom.meter.identity.key.clone();
                let result = match verified {
                    Ok(()) => {
                        reads
                            .call_digest(
                                record,
                                prev,
                                preview,
                                self.reserve(
                                    &route,
                                    &account,
                                    lease.token,
                                    generation,
                                    prev,
                                    headroom,
                                ),
                                || self.infer(&account, &route, payer, input),
                            )
                            .await
                    }
                    Err(reason) => Err(reason),
                };
                let _ = self.state.release_lease(lease.token).await;
                Ok(Receipt {
                    attempt: result?,
                    harness: Some(account.id.0),
                    provider: Some(account.provider),
                    model: route.model,
                })
            }
            Helper::Local(model) => {
                verified?;
                let name = format!("ollama:{}", model.id);
                let attempt = reads
                    .call_digest(
                        record,
                        prev,
                        preview,
                        self.reserve_local(&name, lineage),
                        || opencode::run(&model, self.grant.max_microfuel, input),
                    )
                    .await?;
                Ok(Receipt {
                    attempt,
                    harness: None,
                    provider: None,
                    model: name,
                })
            }
        }
    }

    async fn reserve_local(
        &self,
        model: &str,
        lineage: (u64, u64),
    ) -> Result<Reserved, &'static str> {
        let Authority::Automatic(approval) = &self.authority else {
            return Err("withdrawn");
        };
        if !approval.job.policy.fallbacks.contains(&Fallback::Opencode)
            || !automatic::current(self.state, approval).await
        {
            return Err("withdrawn");
        }
        let approval = approval.clone();
        let history = history_op(&self.history, Ok).await?;
        let model = model.to_owned();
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
                    history
                        .hold_summary_source(host, session)
                        .map_err(|e| e.to_string())
                },
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("budget")
    }
}

// spec[impl helper.call-cap]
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

async fn estimate(path: &Path, route: &ModelRoute, input: &Input<'_>) -> Option<u64> {
    let usage = estimated_usage(input)?;
    price(path, route.provider, &route.model, &usage)
        .await
        .map(|(cost, _)| cost)
        .filter(|&n| n > 0)
}

pub(super) async fn preflight(account: &AccountRecord, route: &ModelRoute, max: u64) -> bool {
    // A pre-input handshake may launch a client. Never hold the pool or
    // history locks while probing it and never probe a leased subscription.
    if account.active_sessions != 0 || account.provider != route.provider {
        return false;
    }
    let account = account.clone();
    let route = route.clone();
    crate::blocking::run(move || digest::eligible(&account, &route, max))
        .await
        .unwrap_or(false)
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
        ProviderKind::Claude => false,
    }
}

// A Gemini quota bar alone cannot distinguish a personal subscription
// from a managed workspace. Require the native usage receipt to identify
// a supported plan, even when the CLI can disable voluntary overage.
fn personal_agy_plan(plan: Option<&str>) -> bool {
    matches!(plan, Some("Google AI Pro" | "Google AI Ultra"))
}

pub(super) fn can_meter(account: &AccountRecord, meter: &crate::trail::Capacity) -> bool {
    let plan = meter.identity.plan.as_deref();
    !meter.identity.key.is_empty()
        && plan.is_some_and(|s| !s.is_empty())
        && (account.provider != ProviderKind::Antigravity || personal_agy_plan(plan))
        && account.usage.as_ref().is_some_and(|usage| {
            usage.observed_at_secs == meter.at
                && healthy(account.provider, usage, DaemonState::now_secs())
        })
}

// Small automatic calls can use a complete native quota reading while a
// sparse local history is still calibrating. Ignore no applicable meters.
// For Gemini the host alone knows the unique group that funds this model.
pub(super) fn matches_report(
    account: &AccountRecord,
    fit: &Value,
    quote: CapacityQuote,
    max: u64,
    now: u64,
) -> bool {
    let Some(usage) = &account.usage else {
        return false;
    };
    let Some(mut buckets) = current_buckets(fit, quote, now) else {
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
        ProviderKind::Claude => return false,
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
            name.contains("gemini") || name.contains("hydrogen")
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
            let profile = Path::new(account.config_dir.as_deref()?)
                .canonicalize()
                .ok()?;
            if profile != home.join(".gemini/antigravity-cli").canonicalize().ok()? {
                return None;
            }
            let mut cmd = tokio::process::Command::new(bin);
            cmd.current_dir(&home)
                .env_clear()
                .env("HOME", &home)
                .env("PATH", "/usr/bin:/bin")
                .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
                .env("BROWSER", "/usr/bin/false")
                .args(["usage", "--json"]);
            let bytes = revisions::pipe(cmd, None, 256 * 1024).await?;
            let raw = std::str::from_utf8(&bytes).ok()?;
            (
                vapor_providers::antigravity::parse_agy_usage_json(raw, now).ok()?,
                crate::trail::agy_identity(raw)?,
            )
        }
        ProviderKind::Claude => return None,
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
    use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

    // spec[verify helper.call-cap]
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

    // spec[verify helper.headroom] spec[verify helper.call-cap]
    #[test]
    fn only_complete_matching_codex_windows_can_back_a_small_estimate() {
        for primary in [true, false] {
            let (a, report) = fixture(ProviderKind::Codex, primary);
            let ok = |r: &Value| matches_report(&a, r, QUOTE, 2_000_000, NOW + 1);
            assert!(ok(&report));
            assert!(!matches_report(&a, &report, QUOTE, 2_000_001, NOW));
            assert!(!matches_report(&a, &report, QUOTE, 2_000_000, NOW + 301));
            assert!(!matches_report(
                &a,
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
            assert!(!matches_report(&limited, &report, QUOTE, 2_000_000, NOW));
            let mut clear = report;
            clear["fit"] = json!("yes");
            for b in clear["buckets"].as_array_mut().unwrap() {
                b["fit"] = json!("yes");
            }
            assert!(matches_report(&a, &clear, QUOTE, 3_000_000, NOW));
        }
    }

    // spec[verify helper.headroom] spec[verify helper.no-step-up]
    #[test]
    fn a_known_disjoint_meter_does_not_hide_gemini_or_authorize_a_mixed_limit() {
        let (mut a, mut report) = fixture(ProviderKind::Antigravity, true);
        let ok = |a: &AccountRecord, r: &Value| matches_report(a, r, QUOTE, 2_000_000, NOW);
        assert!(ok(&a, &report));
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
