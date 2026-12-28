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

const KEY: &str = "usage_series";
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
        return Some("weekly".into());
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
    pub(crate) fn observe(
        &self,
        id: &AccountId,
        kind: ProviderKind,
        usage: &UsageSnapshot,
        stamp: Option<String>,
    ) -> bool {
        let mut all = lock(&self.series);
        let (long, short) = usage.shared_limits();
        let period = long.map(|w| w.window_secs);
        let at = usage.observed_at_secs;
        let bucket = bucket(kind, usage);
        if let Some(last) = all.get(id)
            && last.stamp == stamp
            && last.bucket == bucket
            && at >= last.since
            && (period == last.period || (period.is_none() && short.is_some()))
        {
            return false;
        }
        all.insert(
            id.clone(),
            Series {
                stamp,
                period,
                bucket,
                since: at,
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
            plans.observe(&row.id, row.provider, &prior, Some(stamp));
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
            Some(stamp)
        ));
        facts.plans = plans.snapshot(now);
        assert_eq!(speed(&facts), None);
        assert_eq!(facts.read(&history, now).clients[0].left, Some(50));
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
                plans.observe(&row.id, row.provider, &meter, Some(stamp)),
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
        assert!(plans.observe(&row.id, row.provider, &meter, Some(stamp)));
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
