// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Rolling-window harness health telemetry and exact integer health scoring.

use vapor_proto::{
    AccountRecord, BasisPoints, ExclusiveSlotMeta, HarnessHealthEvent, HarnessHealthEventKind,
    HarnessHealthSummary, PoolSnapshot, ProviderKind,
};

/// For the doctor's live snapshot only. A missing meter alone could
/// mean a new or unmetered login. Keep account IDs and raw errors out
/// of the diagnostic, and never write it into the saved pool.
pub fn mark_failed_usage(snapshot: &mut PoolSnapshot, failed: impl Fn(&AccountRecord) -> bool) {
    for provider in ProviderKind::ALL {
        let key = failed_usage_key(provider);
        snapshot.metadata.remove(&key);
        if snapshot.accounts.iter().any(|a| {
            a.provider == provider
                && a.readiness == vapor_proto::AccountReadiness::Ready
                && a.usage.is_none()
                && failed(a)
        }) {
            snapshot.metadata.insert(key, "1".into());
        }
    }
}

pub fn usage_failed(snapshot: &PoolSnapshot, provider: ProviderKind) -> bool {
    snapshot
        .metadata
        .get(&failed_usage_key(provider))
        .is_some_and(|s| s == "1")
}

fn failed_usage_key(provider: ProviderKind) -> String {
    format!("usage_refresh_failed.{}", provider.as_str())
}

/// Short rolling health window length in seconds (5 minutes).
pub const SHORT_HEALTH_WINDOW_SECS: u64 = 5 * 60;

/// Longer yield and reset-quality window length in seconds (7 days).
pub const LONG_HEALTH_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// Health score below this threshold marks a harness as degraded.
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

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::{AccountId, AccountReadiness, ProviderKind};

    fn sample_harness(id: &str) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn a_failed_refresh_follows_only_ready_unmetered_logins_and_clears_on_recovery() {
        let mut other = sample_harness("codex:unavailable");
        other.provider = ProviderKind::Codex;
        let mut signed_out = sample_harness("claude:signed-out");
        signed_out.readiness = AccountReadiness::SignedOut;
        let mut metered = sample_harness("claude:metered");
        metered.usage = Some(Default::default());
        let mut pool = PoolSnapshot {
            generated_at_secs: 20,
            accounts: vec![sample_harness("claude:new"), signed_out, metered, other],
            leases: vec![],
            metadata: [("keep".into(), "value".into())].into(),
        };
        let original = pool.clone();
        mark_failed_usage(&mut pool, |row| row.id.0 != "claude:new");
        for provider in ProviderKind::ALL {
            assert_eq!(
                usage_failed(&pool, provider),
                provider == ProviderKind::Codex
            );
        }
        assert_eq!(pool.metadata.len(), 2);
        assert_eq!(pool.metadata["usage_refresh_failed.codex"], "1");

        // Even a lingering failure marker cannot override a fresh reading.
        pool.accounts[3].usage = Some(Default::default());
        mark_failed_usage(&mut pool, |row| row.id.0 != "claude:new");
        assert_eq!(pool.metadata, original.metadata);
        pool.accounts[3].usage = None;
        mark_failed_usage(&mut pool, |_| true);
        assert!(usage_failed(&pool, ProviderKind::Claude));
        assert!(usage_failed(&pool, ProviderKind::Codex));
        mark_failed_usage(&mut pool, |_| false);
        assert_eq!(pool, original);
    }

    #[test]
    fn a_failed_sign_in_and_an_error_mark_only_their_own_harness_degraded() {
        let a = sample_harness("claude:a");
        let b = sample_harness("claude:b");
        let events = [
            HarnessHealthEventKind::AuthFailure,
            HarnessHealthEventKind::TransientError,
        ]
        .map(|kind| HarnessHealthEvent {
            account_id: a.id.clone(),
            provider: a.provider,
            recorded_at_secs: 1_060,
            kind,
            value: 1,
        });
        assert!(summarize_harness_health(&a, &events, 1_100).degraded);
        assert!(!summarize_harness_health(&b, &events, 1_100).degraded);
    }

    #[test]
    fn each_health_window_includes_its_cutoff_and_excludes_future_or_unrelated_events() {
        use HarnessHealthEventKind::*;
        let a = sample_harness("work");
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
        let a = sample_harness("agy:one");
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
