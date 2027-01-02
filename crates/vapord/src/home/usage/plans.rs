// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which readings can measure the speed of a login, and how much work its week holds.

use super::{DaemonState, Mutex, Secs, lock};
use crate::trail::Binding;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use vapor_core::usage_outlook::Meter;
use vapor_proto::{AccountId, PoolSnapshot, ProviderKind, UsageSnapshot};
use vapor_providers::trail::{account_key, provider};

/// 0.8.19 saved `usage_series`, where every login begins at the first reading after the update.
const KEY: &str = "usage_plans";
const HOUR: Secs = 3_600;
const WEEK: Secs = 7 * 24 * HOUR;

/// Only an equality check survives a restart. The display and Trail each require a fresh
/// identity from the client. Neither can use this stamp to identify a login.
pub(crate) fn fingerprint(kind: ProviderKind, subject: &str, plan: Option<&str>) -> String {
    account_key(kind, &serde_json::json!([subject, plan]).to_string())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Series {
    stamp: Option<String>,
    period: Option<Secs>,
    bucket: Option<String>,
    pub(super) since: Secs,
    #[serde(skip)]
    fuel: Option<(Secs, f64)>,
}

/// Trail totals calls by provider. It can't apportion them between Gemini and
/// third-party groups. A change of group ends a measurement even on the same plan.
fn bucket(kind: ProviderKind, usage: &UsageSnapshot) -> Option<String> {
    if kind != ProviderKind::Antigravity {
        return Some(crate::trail::long_bucket(kind, usage).into());
    }
    let [group] = usage.groups.as_slice() else {
        return None;
    };
    (vapor_providers::antigravity::is_gemini_group(group)
        && group.name.len() <= 80
        && group.weekly == usage.weekly)
        .then(|| format!("group-{}-weekly", group.name))
}

#[derive(Debug, Default)]
pub(crate) struct Plans {
    series: Mutex<BTreeMap<AccountId, Series>>,
    next: Mutex<Secs>,
}

impl Plans {
    pub(crate) fn stamp(&self, id: &AccountId) -> Option<String> {
        lock(&self.series).get(id)?.stamp.clone()
    }

    pub(crate) fn save(&self, pool: &mut PoolSnapshot) {
        let mut series = lock(&self.series);
        series.retain(|id, _| pool.accounts.iter().any(|row| row.id == *id));
        if !series.is_empty() {
            pool.metadata
                .insert(KEY.into(), serde_json::json!(*series).to_string());
        }
    }

    pub(crate) fn restore(&self, pool: &PoolSnapshot) {
        if let Some(data) = pool.metadata.get(KEY)
            && let Ok(saved) = serde_json::from_str(data)
        {
            *lock(&self.series) = saved;
        }
    }

    /// The caller holds the ledger and has ruled out an older reply. Losing a plan or a
    /// payer also ends a series. An unanswered probe never gets here.
    ///
    /// Vapor may have read this login before it kept a series for it. If it is `known` and
    /// nobody has seen its account change, those readings count too, and its series has no start.
    /// Such a series learns its plan and period from the first reading that has them.
    pub(crate) fn observe(
        &self,
        id: &AccountId,
        kind: ProviderKind,
        usage: &UsageSnapshot,
        stamp: Option<String>,
        known: bool,
    ) -> bool {
        let mut all = lock(&self.series);
        let (long, short) = usage.shared_limits();
        let period = long.map(|w| w.window_secs);
        let at = usage.observed_at_secs;
        let bucket = bucket(kind, usage);
        if let Some(last) = all.get_mut(id)
            // Without a stamp, a series can't tell one account from another.
            && (known || last.stamp.is_some())
            && last.bucket == bucket
            && at >= last.since
        {
            if last.since == 0 {
                last.stamp = last.stamp.take().or_else(|| stamp.clone());
                last.period = last.period.or(period);
            }
            if last.stamp == stamp
                && (period == last.period || (period.is_none() && short.is_some()))
            {
                return false;
            }
        }
        let since = if known && !all.contains_key(id) {
            0
        } else {
            at
        };
        all.insert(
            id.clone(),
            Series {
                stamp,
                period,
                bucket,
                since,
                fuel: None,
            },
        )
        .is_some()
    }

    pub(super) fn snapshot(&self, now: Secs) -> BTreeMap<AccountId, Series> {
        let mut plans = lock(&self.series).clone();
        for plan in plans.values_mut() {
            plan.fuel = plan
                .fuel
                .filter(|(at, _)| *at <= now && now - *at < 2 * HOUR);
        }
        plans
    }

    /// One read for all subscriptions, off the probe and screen paths. A late report can
    /// supply a weight only for the same uninterrupted series.
    pub(crate) fn refresh(
        &self,
        state: &DaemonState,
        path: &Path,
        bindings: &HashMap<AccountId, Binding>,
        now: Secs,
    ) {
        let mut next = lock(&self.next);
        if bindings.len() < 2 || (*next > now && *next - now <= HOUR) {
            return;
        }
        let series = self.snapshot(now);
        let targets: Vec<_> = bindings
            .iter()
            .filter_map(|(id, binding)| {
                let plan = binding
                    .plan
                    .as_deref()
                    .filter(|p| !p.eq_ignore_ascii_case("unknown"))?;
                let stamp = fingerprint(binding.provider, &binding.key, Some(plan));
                let current = series.get(id)?;
                if current.stamp.as_ref() != Some(&stamp) || current.period != Some(WEEK) {
                    return None;
                }
                Some((
                    id.clone(),
                    binding.clone(),
                    stamp,
                    current.since,
                    current.bucket.clone()?,
                ))
            })
            .collect();
        if targets.len() < 2 {
            return;
        }
        *next = now.saturating_add(HOUR);
        let (path, state) = (path.to_owned(), state.clone());
        tokio::spawn(async move {
            let mut cmd = tokio::process::Command::new(path);
            cmd.arg("quota-windows")
                .arg("--since")
                .arg(now.saturating_sub(2 * WEEK).to_string());
            let Some(bytes) = crate::trail::revisions::pipe(cmd, None, 4 * 1024 * 1024).await
            else {
                return;
            };
            let Ok(report) = serde_json::from_slice::<Value>(&bytes) else {
                return;
            };
            let Some(windows) = report["windows"].as_array() else {
                return;
            };
            let plans = &state.usage_notes().plans;
            for (id, binding, stamp, since, bucket) in targets {
                let Some(row) = state.account(&id).await else {
                    continue;
                };
                if binding.current(&row, DaemonState::now_secs()).is_none() {
                    continue;
                }
                let matching = windows.iter().filter(|w| {
                    w["provider"] == provider(binding.provider)
                        && w["account"] == binding.key
                        && w["plan"].as_str() == binding.plan.as_deref()
                        && w["bucket"] == bucket
                });
                let fuel = weekly_fuel(matching, since.max(now.saturating_sub(2 * WEEK)), now);
                if let Some(current) = lock(&plans.series).get_mut(&id)
                    && current.since == since
                    && current.stamp.as_ref() == Some(&stamp)
                    && current.bucket.as_ref() == Some(&bucket)
                    && current.period == Some(WEEK)
                {
                    current.fuel = fuel.map(|amount| (now, amount));
                }
            }
            crate::home::touch(&state);
        });
    }
}

/// Trail groups by reset. A change of plan can keep that reset, so the first reading must
/// also belong to this series. Reject partial attribution, unpriced calls, and drops.
/// Require ten points across several intervals to limit the effect of whole-point rounding.
fn weekly_fuel<'a>(
    windows: impl IntoIterator<Item = &'a Value>,
    since: Secs,
    now: Secs,
) -> Option<f64> {
    let (mut points, mut fuel, mut spans, mut calls) = (0.0, 0.0, 0_u64, 0_u64);
    for w in windows {
        let (first, last) = (w["first_at"].as_u64()?, w["last_at"].as_u64()?);
        if first < since
            || last > now
            || first >= last
            || last - first > WEEK
            || w["reset"].as_u64()? <= last
            || w["unbound_calls"] != 0
            || w["calls"].as_u64()? != w["priced_calls"].as_u64()?
            || w["complete_spans"].as_u64()?.checked_add(1)? != w["readings"].as_u64()?
        {
            continue;
        }
        let movement = w["complete_movement_pp"].as_f64()?;
        let amount = w["complete_priced_fuel"].as_f64()?;
        let (start, end) = (w["first_used"].as_f64()?, w["last_used"].as_f64()?);
        if !(0.0..=100.0).contains(&start)
            || !(start..=100.0).contains(&end)
            || (end - start - movement).abs() > 1e-6
            || movement < 0.0
            || amount < 0.0
        {
            return None;
        }
        if movement == 0.0 || amount == 0.0 || w["calls"] == 0 {
            continue;
        }
        points += movement;
        fuel += amount;
        spans = spans.checked_add(w["complete_spans"].as_u64()?)?;
        calls = calls.checked_add(w["calls"].as_u64()?)?;
    }
    let full = 100.0 * fuel / points;
    (points >= 10.0 && spans >= 3 && calls >= 3 && full.is_finite() && full > 0.0).then_some(full)
}

/// A login without a measurement gets the mean of the measured weeks. With fewer than
/// two measurements, a percentage on one login has the same weight as on any other.
pub(super) fn weight(plans: &BTreeMap<AccountId, Series>, meters: &mut [Meter], now: Secs) {
    let measured: Vec<_> = meters
        .iter_mut()
        .filter_map(|m| {
            let (_, fuel) = plans.get(&AccountId(m.id.clone()))?.fuel?;
            (m.usable && m.readings.iter().any(|r| r.from_secs <= now)).then_some((m, fuel))
        })
        .collect();
    if measured.len() < 2 {
        return;
    }
    let mean = measured.iter().map(|(_, f)| f).sum::<f64>() / measured.len() as f64;
    if !mean.is_finite() || measured.iter().any(|(_, f)| f / mean < 1e-9) {
        return;
    }
    for (meter, amount) in measured {
        meter.size = amount / mean;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::usage::rows::{Facts, History};
    use crate::home::usage::tests::login;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;

    // [usage.forecast]
    #[test]
    fn a_second_group_ends_a_gemini_measurement() {
        let row = login("a", 6_000, WEEK);
        let mut usage = row.usage.unwrap();
        let plans = Plans::default();
        let group = vapor_proto::QuotaGroup {
            name: "gemini".into(),
            models: Vec::new(),
            five_hour: None,
            weekly: usage.weekly.clone(),
        };
        usage.groups.push(group.clone());
        let observe = |usage: &UsageSnapshot| {
            plans.observe(
                &row.id,
                ProviderKind::Antigravity,
                usage,
                Some("same".into()),
                false,
            )
        };
        assert!(!observe(&usage));
        lock(&plans.series).get_mut(&row.id).unwrap().fuel = Some((NOW, 3000.0));
        usage.observed_at_secs += HOUR;
        usage.groups.push(vapor_proto::QuotaGroup {
            name: "other".into(),
            ..group
        });
        assert!(observe(&usage));
        assert_eq!(plans.snapshot(NOW)[&row.id].fuel, None);
        usage.groups.pop();
        usage.observed_at_secs += HOUR;
        assert!(observe(&usage));
        assert_eq!(plans.snapshot(NOW)[&row.id].since, usage.observed_at_secs);
    }

    // [usage.forecast] [usage.login]
    #[test]
    fn pooled_weeks_follow_measured_fuel_until_the_plan_changes() {
        let mut big = login("large", 8_000, WEEK);
        let mut alias = login("alias", 8_000, WEEK);
        for (row, other) in [(&mut big, "alias"), (&mut alias, "large")] {
            row.facets.insert(
                vapor_proto::NATIVE_LOGIN.into(),
                json!({"email":"a@example.test","same_login_as":[other]}),
            );
        }
        let small = login("small", 2_000, WEEK);
        let now = big.usage.as_ref().unwrap().observed_at_secs;
        let mut held = login("held", 0, WEEK);
        held.readiness = vapor_core::ranking::hold_readiness(String::new(), None);
        let plans = Plans::default();
        for (row, amount) in [
            (&big, 3000.0),
            (&alias, 3000.0),
            (&small, 1000.0),
            (&held, 9000.0),
        ] {
            let mut prior = row.usage.clone().unwrap();
            prior.observed_at_secs = now - 3 * HOUR;
            let stamp = fingerprint(row.provider, &row.id.0, Some("promax"));
            plans.observe(&row.id, row.provider, &prior, Some(stamp), false);
            lock(&plans.series).get_mut(&row.id).unwrap().fuel = Some((now, amount));
        }
        let mut facts = Facts {
            rows: vec![big.clone(), alias, small, held],
            plans: plans.snapshot(now),
            ..Default::default()
        };
        let empty = History::new();
        assert_eq!(facts.read(&empty, now).clients[0].left, Some(65));
        // The alias and the hold cannot change the 2000 fuel imputed to a new login.
        facts.rows.push(login("new", 5_000, WEEK));
        assert_eq!(facts.read(&empty, now).clients[0].left, Some(60));
        facts.plans = plans.snapshot(now + 2 * HOUR);
        assert_eq!(facts.read(&empty, now + 2 * HOUR).clients[0].left, Some(50));

        facts.rows.retain(|r| r.id == big.id || r.id.0 == "small");
        let prior = vapor_proto::UsageReading {
            from_secs: now - 3 * HOUR,
            to_secs: now - HOUR,
            weekly: login("large", 9_000, WEEK).usage.unwrap().weekly.unwrap(),
            five_hour: None,
        };
        let history = History::from([(big.id.clone(), vec![prior])]);
        let speed = |facts: &Facts| {
            facts
                .read(&history, now)
                .logins
                .into_iter()
                .find(|l| l.id == "large")
                .unwrap()
                .speed
        };
        facts.plans = plans.snapshot(now);
        assert!(speed(&facts).is_some());
        let stamp = fingerprint(big.provider, &big.id.0, Some("pro"));
        assert!(plans.observe(
            &big.id,
            big.provider,
            big.usage.as_ref().unwrap(),
            Some(stamp),
            true
        ));
        facts.plans = plans.snapshot(now);
        assert_eq!(speed(&facts), None);
        assert_eq!(facts.read(&history, now).clients[0].left, Some(50));
    }

    // [usage.forecast] Keep the monthly meter out of the same login's weekly training data.
    #[test]
    fn grok_measurements_keep_the_period_reported_by_the_cli() {
        let mut usage = login("a", 6_000, 86_400).usage.unwrap();
        let bucket_name = |usage: &UsageSnapshot| bucket(ProviderKind::Grok, usage);
        usage.weekly.as_mut().unwrap().window_secs = WEEK;
        assert_eq!(bucket_name(&usage).as_deref(), Some("weekly"));
        usage.weekly.as_mut().unwrap().window_secs = 30 * 24 * HOUR;
        assert_eq!(bucket_name(&usage).as_deref(), Some("monthly"));
    }

    // [usage.forecast] [usage.login]
    #[test]
    fn a_return_to_the_same_plan_begins_another_series_even_after_a_restart() {
        let row = login("a", 6_000, 86_400);
        let mut meter = row.usage.clone().unwrap();
        let mut file = PoolSnapshot {
            accounts: vec![row.clone()],
            ..Default::default()
        };
        let mut plans = Plans::default();
        for (i, (payer, plan, changed)) in [
            ("one", Some("promax"), false),
            ("one", Some("promax"), false),
            ("one", Some("pro"), true),
            ("one", Some("promax"), true),
            ("two", Some("promax"), true),
            ("two", None, true),
            ("two", Some("pro"), true),
        ]
        .into_iter()
        .enumerate()
        {
            let stamp = fingerprint(row.provider, payer, plan);
            meter.observed_at_secs = NOW + 180 * i as u64;
            assert_eq!(
                plans.observe(&row.id, row.provider, &meter, Some(stamp), i > 0),
                changed
            );
            plans.save(&mut file);
            assert!(!file.metadata[KEY].contains("promax"));
            plans = Plans::default();
            plans.restore(&file);
            let first = if i == 1 { NOW } else { meter.observed_at_secs };
            assert_eq!(plans.snapshot(NOW + 2_000)[&row.id].since, first);
            assert_eq!(
                plans.stamp(&row.id),
                Some(fingerprint(row.provider, payer, plan))
            );
        }
        meter.observed_at_secs += 180;
        meter.weekly.as_mut().unwrap().window_secs = 30 * 86_400;
        let stamp = fingerprint(row.provider, "two", Some("pro"));
        assert!(plans.observe(&row.id, row.provider, &meter, Some(stamp), true));
    }

    /// Vapor has days of readings from before it kept the start of a plan. An update must not
    /// hide them, or every speed and the forecast are gone for hours.
    // [usage.forecast] [usage.login]
    #[test]
    fn an_update_keeps_the_speed_of_a_login_that_vapor_has_read_before() {
        let row = login("a", 6_000, WEEK);
        let usage = row.usage.clone().unwrap();
        let now = usage.observed_at_secs;
        let earlier = vapor_proto::UsageReading {
            from_secs: now - 5 * HOUR,
            to_secs: now - HOUR,
            weekly: login("a", 9_000, WEEK).usage.unwrap().weekly.unwrap(),
            five_hour: None,
        };
        let history = History::from([(row.id.clone(), vec![earlier])]);
        let speed = |plans: &Plans| {
            let facts = Facts {
                rows: vec![row.clone()],
                plans: plans.snapshot(now),
                ..Default::default()
            };
            facts.read(&history, now).logins[0].speed
        };
        let plan = |name| Some(fingerprint(row.provider, "one", Some(name)));
        // Codex can report its five hours alone, and a carried limit names no plan.
        let mut short = usage.clone();
        short.five_hour = short.weekly.take();
        short.five_hour.as_mut().unwrap().window_secs = 5 * HOUR;
        // 0.8.19 began each login at its first reading after the update.
        let cut = json!({"a": {
            "stamp": plan("pro"), "period": WEEK, "bucket": "weekly", "since": now,
        }});
        for saved in [None, Some(cut.to_string())] {
            let mut file = PoolSnapshot {
                accounts: vec![row.clone()],
                ..Default::default()
            };
            file.metadata
                .extend(saved.map(|saved| ("usage_series".into(), saved)));
            for (usage, stamp) in [
                (&short, None),
                (&usage, None),
                (&short, plan("pro")),
                (&usage, plan("pro")),
            ] {
                let plans = Plans::default();
                plans.restore(&file);
                assert!(!plans.observe(&row.id, row.provider, usage, stamp, true));
                assert!(speed(&plans).is_some());
                plans.save(&mut file);
            }
            let plans = Plans::default();
            plans.restore(&file);
            assert!(plans.observe(&row.id, row.provider, &usage, plan("max"), true));
            assert_eq!(speed(&plans), None);
        }
        // What a login did before Vapor first read it is unknown.
        let plans = Plans::default();
        assert!(!plans.observe(&row.id, row.provider, &usage, plan("pro"), false));
        assert_eq!(plans.snapshot(now)[&row.id].since, now);
        // Another account signs in before the login has named a plan.
        for stamp in [None, plan("pro")] {
            let plans = Plans::default();
            assert!(!plans.observe(&row.id, row.provider, &usage, None, true));
            assert!(speed(&plans).is_some());
            assert!(plans.observe(&row.id, row.provider, &usage, stamp, false));
            assert_eq!(speed(&plans), None);
        }
    }

    /// Claude Code logins whose client answers from files.
    #[cfg(unix)]
    struct Logins {
        home: crate::TempDir,
        state: DaemonState,
        now: Secs,
    }

    #[cfg(unix)]
    impl Logins {
        fn new() -> Self {
            let home = crate::TempDir::new("vapor-plans");
            vapor_test_support::write_ready_script(
                home.join("claude"),
                r#"#!/bin/sh
[ "$1" != auth ] || exec cat "$CLAUDE_CONFIG_DIR/status.json"
exec cat "$CLAUDE_CONFIG_DIR/usage.json"
"#,
                0o755,
            );
            Self {
                home,
                state: DaemonState::new(Default::default(), None, None),
                now: DaemonState::now_secs(),
            }
        }

        fn status(account: &str, plan: &str) -> Value {
            json!({"loggedIn": true, "orgId": account, "subscriptionType": plan})
        }

        /// Vapor read this login a minute ago if it knows its `account`.
        async fn add(&self, id: &str, account: Option<&str>, five_hours_full: bool) {
            let mut row = login(id, 6_000, WEEK);
            row.provider = ProviderKind::Claude;
            row.config_dir = Some(self.home.join(id).to_string_lossy().into_owned());
            row.usage = row.usage.filter(|_| account.is_some());
            if let (Some(usage), Some(account)) = (&mut row.usage, account) {
                usage.observed_at_secs = self.now - 60;
                usage.weekly.as_mut().unwrap().resets_at_secs = Some(self.now + WEEK);
                usage.five_hour = five_hours_full.then(|| vapor_proto::QuotaWindow {
                    used: vapor_proto::BasisPoints::FULL,
                    resets_at_secs: Some(self.now + HOUR),
                    window_secs: 5 * HOUR,
                });
                let payer = crate::probe::payer(&Self::status(account, "pro"));
                self.state.usage_payers().note(&row.id, payer);
            }
            self.state.upsert_account(row).await.unwrap();
        }

        /// What the client answers from here on, and what Vapor makes of that.
        async fn read(&self, id: &str, account: &str, plan: &str, limits: &str) -> Series {
            let folder = self.home.join(id);
            std::fs::create_dir_all(&folder).unwrap();
            let usage = json!({
                "type": "result", "num_turns": 0, "total_cost_usd": 0, "result": limits,
            });
            let status = Self::status(account, plan);
            for (name, said) in [("status.json", status), ("usage.json", usage)] {
                std::fs::write(folder.join(name), said.to_string()).unwrap();
            }
            let client = self.home.join("claude");
            self.state
                .probe_local_usage_with_home_and_bins(
                    &self.home,
                    "missing-agy",
                    client.to_str().unwrap(),
                    "missing-codex",
                )
                .await
                .unwrap();
            let mut plans = self.state.usage_notes().plans.snapshot(self.now);
            plans.remove(&AccountId(id.into())).unwrap()
        }

        fn resets(&self, id: &str) -> usize {
            let id = AccountId(id.into());
            self.state.quota_history(Some(&id), 0).unwrap().marks.len()
        }
    }

    #[cfg(unix)]
    const WEEK_ONLY: &str = "Current week (all models): 40% used · resets 3pm (UTC)";

    // [usage.forecast]
    #[cfg(unix)]
    #[tokio::test]
    async fn an_update_keeps_the_readings_of_the_same_account_only() {
        let logins = Logins::new();
        let now = logins.now;
        for (id, before) in [
            ("same", Some("same")),
            ("other", Some("gone")),
            ("new", None),
        ] {
            logins.add(id, before, false).await;
            let since = logins.read(id, id, "pro", WEEK_ONLY).await.since;
            match id {
                "same" => assert_eq!(since, 0),
                "other" => assert!(since >= now - 60),
                _ => assert!(since >= now),
            }
        }
    }

    /// Claude Code can leave a full limit out of its report. Vapor keeps that limit until it
    /// ends, and the login goes on.
    // [usage.forecast] [usage.login]
    #[cfg(unix)]
    #[tokio::test]
    async fn a_full_limit_that_the_client_leaves_out_ends_no_measurement() {
        let logins = Logins::new();
        let session = |used: u8| format!("Current session: {used}% used · resets 3pm (UTC)");
        let both = |used| format!("{}\n{WEEK_ONLY}", session(used));
        logins.add("a", Some("one"), false).await;
        for limits in [both(100), WEEK_ONLY.into(), WEEK_ONLY.into(), both(1)] {
            let series = logins.read("a", "one", "pro", &limits).await;
            assert_eq!(series.since, 0, "{limits}");
            assert!(series.stamp.is_some(), "{limits}");
        }
        assert_eq!(logins.resets("a"), 1, "the five hours started over");

        // Another plan ends it even then. The full limit has an old clock, so the next
        // reading begins the new series.
        logins.read("a", "one", "pro", &both(100)).await;
        let carried = logins.read("a", "one", "max", WEEK_ONLY).await;
        assert!(carried.since > 0 && carried.stamp.is_none());
        let next = logins.read("a", "one", "max", &both(1)).await;
        assert!(next.since >= carried.since && next.stamp.is_some());
        assert_eq!(logins.resets("a"), 1, "another plan is no reset");
    }

    // [usage.forecast]
    #[cfg(unix)]
    #[tokio::test]
    async fn another_account_begins_again_even_before_the_login_named_a_plan() {
        let logins = Logins::new();
        logins.add("a", Some("one"), true).await;
        let first = logins.read("a", "one", "pro", WEEK_ONLY).await;
        assert_eq!((first.since, first.stamp), (0, None), "a limit is carried");
        let fresh = WEEK_ONLY.replace("40%", "5%");
        let other = logins.read("a", "two", "pro", &fresh).await;
        assert!(other.since >= logins.now && other.stamp.is_some());
        assert_eq!(logins.resets("a"), 0, "another account is no reset");
    }

    // [usage.forecast]
    #[test]
    fn only_priced_movement_of_the_current_subscription_sizes_a_week() {
        let at = NOW - 86_400;
        let sample = json!({
            "provider":"openai","account":"key","plan":"promax","bucket":"weekly",
            "first_at":at,"last_at":NOW,"first_used":10.0,"last_used":30.0,
            "complete_movement_pp":20.0,"complete_priced_fuel":600.0,
            "complete_spans":12,"readings":13,"reset":NOW+HOUR,
            "calls":16,"priced_calls":16,"unbound_calls":0
        });
        let size = |s: Value| weekly_fuel(&[s], at, NOW);
        assert_eq!(size(sample.clone()), Some(3_000.0));
        let mut flat = sample.clone();
        flat["last_used"] = json!(10.0);
        flat["complete_movement_pp"] = json!(0);
        assert_eq!(weekly_fuel(&[flat, sample.clone()], at, NOW), Some(3_000.0));
        let mut sparse = sample.clone();
        sparse["calls"] = json!(1);
        sparse["priced_calls"] = json!(1);
        assert_eq!(size(sparse), None);
        for (field, value) in [
            ("first_at", json!(at - 1)),
            ("last_at", json!(NOW + 1)),
            ("reset", json!(NOW)),
            ("readings", json!(14)),
            ("complete_movement_pp", json!(30.0)),
            ("complete_spans", json!(1)),
            ("complete_priced_fuel", json!(-1)),
            ("complete_priced_fuel", Value::Null),
            ("priced_calls", json!(15)),
            ("unbound_calls", json!(1)),
        ] {
            let mut bad = sample.clone();
            bad[field] = value;
            assert_eq!(size(bad), None, "{field}");
        }
    }
}
