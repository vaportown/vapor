// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Rolling-window harness health telemetry, exact integer health scoring, and
//! health-aware drain-strategy ranking.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use vapor_proto::{
    AccountId, AccountRecord, BasisPoints, DrainStrategy, ExclusiveSlotMeta, HarnessHealthEvent,
    HarnessHealthEventKind, HarnessHealthSummary,
};

use crate::ranking::{QuotaBucket, RankKey, is_five_hour_demoted, rank_key};

/// Short rolling health window length in seconds (5 minutes).
pub const SHORT_HEALTH_WINDOW_SECS: u64 = 5 * 60;

/// Longer yield and reset-quality window length in seconds (7 days).
pub const LONG_HEALTH_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// Health score below this threshold marks a harness as degraded for routing.
pub const DEGRADED_HEALTH_THRESHOLD_BPS: BasisPoints = BasisPoints(7_000);

/// Latency above which p95 time-to-first-output starts reducing the health score.
const TTFT_PENALTY_START_MS: u32 = 4_000;

/// Summarizes rolling 5-minute reliability/latency and 7-day yield signals for one harness.
#[must_use]
pub fn summarize_harness_health(
    account: &AccountRecord,
    events: &[HarnessHealthEvent],
    now_secs: u64,
) -> HarnessHealthSummary {
    let short_cutoff = now_secs.saturating_sub(SHORT_HEALTH_WINDOW_SECS);
    let long_cutoff = now_secs.saturating_sub(LONG_HEALTH_WINDOW_SECS);

    let mut attempts_5m = 0u32;
    let mut transient_errors_5m = 0u32;
    let mut early_rate_limits_5m = 0u32;
    let mut auth_failures_5m = 0u32;
    let mut stalls_5m = 0u32;
    let mut latencies_5m: Vec<u32> = Vec::new();

    let mut measured_fuel_7d_micro = 0i64;
    let mut completed_attempts_7d = 0u32;
    let mut resets_observed_7d = 0u32;
    let mut earned_resets_7d = 0u32;
    let mut cooldown_secs_7d = 0u64;

    for ev in events {
        if ev.account_id != account.id || ev.recorded_at_secs > now_secs {
            continue;
        }
        let in_short = ev.recorded_at_secs >= short_cutoff;
        let in_long = ev.recorded_at_secs >= long_cutoff;

        if in_short {
            match ev.kind {
                HarnessHealthEventKind::Attempt => attempts_5m = attempts_5m.saturating_add(1),
                HarnessHealthEventKind::TransientError => {
                    transient_errors_5m = transient_errors_5m.saturating_add(1);
                }
                HarnessHealthEventKind::EarlyRateLimit => {
                    early_rate_limits_5m = early_rate_limits_5m.saturating_add(1);
                }
                HarnessHealthEventKind::AuthFailure => {
                    auth_failures_5m = auth_failures_5m.saturating_add(1);
                }
                HarnessHealthEventKind::Stall => stalls_5m = stalls_5m.saturating_add(1),
                HarnessHealthEventKind::LatencyMs => {
                    if let Ok(ms) = u32::try_from(ev.value) {
                        latencies_5m.push(ms);
                    }
                }
                HarnessHealthEventKind::ResetObserved
                | HarnessHealthEventKind::EarnedReset
                | HarnessHealthEventKind::CooldownSecs
                | HarnessHealthEventKind::FuelMeasuredMicro => {}
            }
        }

        if in_long {
            match ev.kind {
                HarnessHealthEventKind::Attempt => {
                    completed_attempts_7d = completed_attempts_7d.saturating_add(1);
                }
                HarnessHealthEventKind::ResetObserved => {
                    resets_observed_7d = resets_observed_7d.saturating_add(1);
                }
                HarnessHealthEventKind::EarnedReset => {
                    earned_resets_7d = earned_resets_7d.saturating_add(1);
                }
                HarnessHealthEventKind::CooldownSecs => {
                    if let Ok(secs) = u64::try_from(ev.value) {
                        cooldown_secs_7d = cooldown_secs_7d.saturating_add(secs);
                    }
                }
                HarnessHealthEventKind::FuelMeasuredMicro => {
                    if ev.value > 0 {
                        measured_fuel_7d_micro = measured_fuel_7d_micro.saturating_add(ev.value);
                    }
                }
                HarnessHealthEventKind::TransientError
                | HarnessHealthEventKind::EarlyRateLimit
                | HarnessHealthEventKind::AuthFailure
                | HarnessHealthEventKind::Stall
                | HarnessHealthEventKind::LatencyMs => {}
            }
        }
    }

    latencies_5m.sort_unstable();
    let ttft_p50_ms = percentile_nearest_rank(&latencies_5m, 50);
    let ttft_p95_ms = percentile_nearest_rank(&latencies_5m, 95);

    let health_score_bps = compute_health_score_bps(
        attempts_5m,
        transient_errors_5m,
        early_rate_limits_5m,
        auth_failures_5m,
        stalls_5m,
        ttft_p95_ms,
    );
    let degraded = health_score_bps < DEGRADED_HEALTH_THRESHOLD_BPS;
    let slot_state = ExclusiveSlotMeta::from_record(account).map(|meta| meta.state);

    HarnessHealthSummary {
        account_id: account.id.clone(),
        label: account.label.clone(),
        provider: account.provider,
        slot_state,
        attempts_5m,
        transient_errors_5m,
        early_rate_limits_5m,
        auth_failures_5m,
        stalls_5m,
        ttft_p50_ms,
        ttft_p95_ms,
        measured_fuel_7d_micro,
        completed_attempts_7d,
        resets_observed_7d,
        earned_resets_7d,
        cooldown_secs_7d,
        health_score_bps,
        degraded,
    }
}

fn percentile_nearest_rank(sorted: &[u32], pct: usize) -> Option<u32> {
    if sorted.is_empty() {
        return None;
    }
    let idx = (sorted.len().saturating_mul(pct))
        .div_ceil(100)
        .saturating_sub(1);
    sorted.get(idx.min(sorted.len() - 1)).copied()
}

/// Computes an exact integer health score in basis points (`0..=10_000`).
///
/// Higher is healthier. Zero observations yield full health (`10_000`).
#[must_use]
pub fn compute_health_score_bps(
    attempts_5m: u32,
    transient_errors_5m: u32,
    early_rate_limits_5m: u32,
    auth_failures_5m: u32,
    stalls_5m: u32,
    ttft_p95_ms: Option<u32>,
) -> BasisPoints {
    let transient_denom = u64::from(attempts_5m.max(transient_errors_5m).max(1));
    let early_denom = u64::from(attempts_5m.max(early_rate_limits_5m).max(1));

    // Each error class uses its own denominator so adding any error can never
    // dilute another class's penalty (strictly monotonic health degradation).
    let transient_penalty = ((u64::from(transient_errors_5m) * 4_000) / transient_denom).min(4_000)
        + u64::from(transient_errors_5m.min(4)) * 250;
    let early_429_penalty = ((u64::from(early_rate_limits_5m) * 5_000) / early_denom).min(5_000)
        + u64::from(early_rate_limits_5m.min(3)) * 500;
    let auth_penalty = u64::from(auth_failures_5m.min(3)) * 3_500;
    let stall_penalty = u64::from(stalls_5m.min(4)) * 1_500;
    let latency_penalty = ttft_p95_ms
        .and_then(|ms| ms.checked_sub(TTFT_PENALTY_START_MS))
        .map_or(0u64, |excess| (u64::from(excess) / 10).min(2_000));

    let total_penalty = transient_penalty
        .saturating_add(early_429_penalty)
        .saturating_add(auth_penalty)
        .saturating_add(stall_penalty)
        .saturating_add(latency_penalty)
        .min(10_000);

    BasisPoints(10_000u16.saturating_sub(total_penalty as u16))
}

/// Deterministic total-order ranking key incorporating health and drain strategy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HealthAwareRankKey {
    /// Degraded harnesses (`health_score_bps < 7_000`) always rank after healthy ones.
    pub degraded: bool,
    /// Five-hour usage at or above 90% stays strictly demoted.
    pub demoted_5h: bool,
    /// In `SequentialDrain`, prefer draining an already-started harness (`used > 0`)
    /// before touching an untouched reserve harness (`used == 0`).
    pub untouched_reserve: bool,
    /// Quota projection bucket (`Spare < Unknown < Even < Short`).
    pub bucket: QuotaBucket,
    /// Higher health score first (bucketed to 500 bps steps to avoid jitter).
    pub health_tier: Reverse<u16>,
    /// Underlying exact integer quota/load key.
    pub base: RankKey,
}

/// Computes the deterministic health-aware rank key for `account`.
#[must_use]
pub fn health_rank_key(
    account: &AccountRecord,
    health: Option<&HarnessHealthSummary>,
    strategy: DrainStrategy,
    now_secs: u64,
) -> HealthAwareRankKey {
    let base = rank_key(account, now_secs);
    let score = health.map_or(BasisPoints::FULL, |h| h.health_score_bps);
    let degraded = health.is_some_and(|h| h.degraded);
    let demoted_5h = is_five_hour_demoted(account);

    let untouched_reserve = match strategy {
        DrainStrategy::SequentialDrain => {
            let has_usage = account.usage.as_ref().is_some_and(|u| {
                let active_window = |w: &vapor_proto::QuotaWindow| {
                    w.used.0 > 0 && w.resets_at_secs.is_none_or(|reset| reset > now_secs)
                };
                u.five_hour.as_ref().is_some_and(active_window)
                    || u.weekly.as_ref().is_some_and(active_window)
            });
            let active_slot = ExclusiveSlotMeta::from_record(account)
                .is_some_and(|m| m.state == vapor_proto::ExclusiveSlotState::Active);
            !has_usage && !active_slot && account.active_sessions == 0
        }
        DrainStrategy::Spread => false,
    };

    // Bucket health into 500 bps bands so tiny latency noise does not thrash sticky order.
    let health_tier = score.0 / 500;

    HealthAwareRankKey {
        degraded,
        demoted_5h,
        untouched_reserve,
        bucket: base.bucket,
        health_tier: Reverse(health_tier),
        base,
    }
}

/// Ranks harnesses using health telemetry and the configured drain strategy.
#[must_use]
pub fn rank_accounts_with_health<'a>(
    accounts: &'a [AccountRecord],
    health: &BTreeMap<AccountId, HarnessHealthSummary>,
    strategy: DrainStrategy,
    now_secs: u64,
) -> Vec<&'a AccountRecord> {
    rank_candidates_with_health(accounts.iter(), health, strategy, now_secs)
}

pub(crate) fn rank_candidates_with_health<'a>(
    accounts: impl Iterator<Item = &'a AccountRecord>,
    health: &BTreeMap<AccountId, HarnessHealthSummary>,
    strategy: DrainStrategy,
    now_secs: u64,
) -> Vec<&'a AccountRecord> {
    let mut keyed: Vec<(HealthAwareRankKey, &'a AccountRecord)> = accounts
        .map(|acc| {
            (
                health_rank_key(acc, health.get(&acc.id), strategy, now_secs),
                acc,
            )
        })
        .collect();
    keyed.sort_by(|(ka, _), (kb, _)| ka.cmp(kb));
    keyed.into_iter().map(|(_, acc)| acc).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::{AccountReadiness, ProviderKind, QuotaWindow, UsageSnapshot};

    fn sample_harness(id: &str, used_pct: u8, active: u32) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: 1_000,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::from_percent(used_pct),
                    resets_at_secs: Some(1_000 + 18_000),
                    window_secs: 18_000,
                }),
                weekly: Some(QuotaWindow {
                    used: BasisPoints::from_percent(used_pct),
                    resets_at_secs: Some(1_000 + 604_800),
                    window_secs: 604_800,
                }),
                groups: vec![],
                earned_reset_available: false,
            }),
            active_sessions: active,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn degraded_harness_ranks_behind_healthy_peer() {
        let a = sample_harness("claude:a", 20, 0);
        let b = sample_harness("claude:b", 40, 0);
        let events = vec![
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: 1_050,
                kind: HarnessHealthEventKind::AuthFailure,
                value: 1,
            },
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: 1_060,
                kind: HarnessHealthEventKind::TransientError,
                value: 1,
            },
        ];
        let mut map = BTreeMap::new();
        map.insert(a.id.clone(), summarize_harness_health(&a, &events, 1_100));
        map.insert(b.id.clone(), summarize_harness_health(&b, &events, 1_100));
        assert!(map[&a.id].degraded);
        assert!(!map[&b.id].degraded);

        let accounts = [a.clone(), b.clone()];
        let ranked =
            rank_accounts_with_health(&accounts, &map, DrainStrategy::SequentialDrain, 1_100);
        assert_eq!(ranked[0].id, b.id);
        assert_eq!(ranked[1].id, a.id);
    }

    #[test]
    fn sequential_drain_prefers_started_harness_over_untouched_reserve() {
        let started = sample_harness("claude:primary", 35, 0);
        let reserve = sample_harness("claude:reserve", 0, 0);
        let map = BTreeMap::new();
        let accounts = [reserve.clone(), started.clone()];
        let ranked =
            rank_accounts_with_health(&accounts, &map, DrainStrategy::SequentialDrain, 1_000);
        assert_eq!(ranked[0].id, started.id);
        assert_eq!(ranked[1].id, reserve.id);
        assert!(!health_rank_key(&reserve, None, DrainStrategy::Spread, 1_000).untouched_reserve);
    }

    #[test]
    fn each_health_window_includes_its_cutoff_and_excludes_future_or_unrelated_events() {
        use HarnessHealthEventKind::*;
        let a = sample_harness("work", 10, 0);
        let now = LONG_HEALTH_WINDOW_SECS + 1;
        let event = |kind, recorded_at_secs, value| HarnessHealthEvent {
            account_id: a.id.clone(),
            provider: a.provider,
            kind,
            recorded_at_secs,
            value,
        };
        let short = now - SHORT_HEALTH_WINDOW_SECS;
        let other = HarnessHealthEvent {
            account_id: AccountId("other".into()),
            ..event(Attempt, now, 1)
        };
        let summary = summarize_harness_health(
            &a,
            &[
                event(Attempt, short, 1),
                event(Attempt, short - 1, 1),
                event(Attempt, 1, 1),
                event(Attempt, 0, 1),
                event(Attempt, now + 1, 1),
                other,
                event(EarlyRateLimit, short, 1),
                event(Stall, now, 1),
                event(Stall, short - 1, 1),
                event(ResetObserved, 1, 1),
                event(CooldownSecs, now, 15),
                event(CooldownSecs, now, -1),
            ],
            now,
        );
        assert_eq!(summary.attempts_5m, 1);
        assert_eq!(summary.completed_attempts_7d, 3);
        assert_eq!(summary.stalls_5m, 1);
        assert_eq!(summary.early_rate_limits_5m, 1);
        assert_eq!(summary.resets_observed_7d, 1);
        assert_eq!(summary.cooldown_secs_7d, 15);
    }

    #[test]
    fn summary_computes_percentiles_and_seven_day_yield() {
        let a = sample_harness("agy:one", 10, 0);
        let now = 10_000;
        let events = vec![
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: now - 10,
                kind: HarnessHealthEventKind::LatencyMs,
                value: 1_000,
            },
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: now - 20,
                kind: HarnessHealthEventKind::LatencyMs,
                value: 3_000,
            },
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: now - 30,
                kind: HarnessHealthEventKind::LatencyMs,
                value: 2_000,
            },
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: now - 3_600,
                kind: HarnessHealthEventKind::FuelMeasuredMicro,
                value: 45_000_000,
            },
            HarnessHealthEvent {
                account_id: a.id.clone(),
                provider: a.provider,
                recorded_at_secs: now - 7_200,
                kind: HarnessHealthEventKind::EarnedReset,
                value: 1,
            },
        ];
        let summary = summarize_harness_health(&a, &events, now);
        assert_eq!(summary.ttft_p50_ms, Some(2_000));
        assert_eq!(summary.ttft_p95_ms, Some(3_000));
        assert_eq!(summary.measured_fuel_7d_micro, 45_000_000);
        assert_eq!(summary.earned_resets_7d, 1);
        assert!(!summary.degraded);
    }

    proptest! {
        #[test]
        fn health_score_is_monotonic_under_more_errors(
            attempts in 0u32..50,
            errs in 0u32..10,
            extra_err in 0u32..5,
            early in 0u32..5,
            auth in 0u32..3,
            stalls in 0u32..3,
            latency in prop::option::of(0u32..30_000),
        ) {
            let base = compute_health_score_bps(attempts, errs, early, auth, stalls, latency);
            let worse = compute_health_score_bps(
                attempts,
                errs + extra_err,
                early,
                auth,
                stalls,
                latency,
            );
            prop_assert!(base.0 <= 10_000);
            prop_assert!(worse.0 <= base.0);
        }
    }
}
