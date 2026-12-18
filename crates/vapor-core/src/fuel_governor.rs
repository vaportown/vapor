// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pool-wide fuel horizon governor for interactive reserve protection and dynamic
//! model-tier modulation under low fuel.

use std::collections::BTreeMap;
use vapor_proto::missions::WorkClass;
use vapor_proto::{
    AccountReadiness, AccountRecord, BasisPoints, ExclusiveSlotMeta, ExclusiveSlotState,
    FuelPressureBand, ModelTier, PoolFuelHorizon, ProviderKind,
};

use crate::mission_routing::ModelFamily;

/// Default estimated full-window microfuel value when a harness has a percentage
/// meter reading without an explicit Trail capacity estimate (100 fuel = 100_000_000 microfuel).
pub const DEFAULT_WINDOW_CAPACITY_MICROFUEL: i64 = 100_000_000;

/// Default interactive reserve protected on the last standing harness (25 fuel).
pub const DEFAULT_INTERACTIVE_RESERVE_MICROFUEL: i64 = 25_000_000;

/// Extra safety headroom above committed Mission demand + reserve before conserving (15 fuel).
pub const DEFAULT_SAFETY_MARGIN_MICROFUEL: i64 = 15_000_000;

/// Remaining percentage floor (in basis points) below which a harness is considered exhausted.
pub const EXHAUSTED_REMAINING_BPS: u16 = 500; // 5%

/// Scheduled Mission pass demand due before the next replenishment window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledMissionDemand {
    pub mission_id: String,
    pub due_at_secs: u64,
    pub estimated_microfuel: i64,
    pub work_class: WorkClass,
}

/// Configuration for pool-wide fuel horizon evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuelGovernorConfig {
    /// Microfuel held back for owner-initiated one-off sessions until fuel returns.
    pub interactive_reserve_microfuel: i64,
    /// Additional margin above committed demand + interactive reserve before conserving.
    pub safety_margin_microfuel: i64,
    /// Reference full-window capacity when Trail has not supplied a per-harness estimate.
    pub default_window_capacity_microfuel: i64,
    /// Remaining bps threshold on the last standing harness that enters `Conserving`.
    pub last_harness_conserve_below_bps: u16,
    /// Remaining bps threshold on the last standing harness that enters `ProtectedReserve`.
    pub last_harness_reserve_below_bps: u16,
}

impl Default for FuelGovernorConfig {
    fn default() -> Self {
        Self {
            interactive_reserve_microfuel: DEFAULT_INTERACTIVE_RESERVE_MICROFUEL,
            safety_margin_microfuel: DEFAULT_SAFETY_MARGIN_MICROFUEL,
            default_window_capacity_microfuel: DEFAULT_WINDOW_CAPACITY_MICROFUEL,
            last_harness_conserve_below_bps: 4_000, // 40%
            last_harness_reserve_below_bps: 1_500,  // 15%
        }
    }
}

/// Evaluates pool-wide fuel pressure across all enrolled harnesses (active and parked).
#[must_use]
pub fn evaluate_pool_horizon(
    accounts: &[AccountRecord],
    provider_filter: Option<ProviderKind>,
    scheduled_missions: &[ScheduledMissionDemand],
    config: &FuelGovernorConfig,
    now_secs: u64,
) -> PoolFuelHorizon {
    let mut active_ready_count = 0u32;
    let mut parked_available_count = 0u32;
    let mut next_replenish_at_secs: Option<u64> = None;
    let mut estimated_pool_remaining_microfuel = 0i64;
    // Only the single-harness case uses the individual reading.
    let mut standing_bps = 0;
    let mut saw_observed_meter = false;

    for acc in accounts {
        if let Some(provider) = provider_filter
            && acc.provider != provider
        {
            continue;
        }
        match acc.readiness {
            AccountReadiness::Held { .. } | AccountReadiness::SignedOut => continue,
            AccountReadiness::Ready => {}
            AccountReadiness::Limited { resets_at_secs, .. } => {
                saw_observed_meter = true;
                if let Some(reset) = resets_at_secs.filter(|&at| at > now_secs) {
                    next_replenish_at_secs =
                        Some(next_replenish_at_secs.map_or(reset, |cur| cur.min(reset)));
                }
            }
        }
        if let Some(usage) = &acc.usage {
            saw_observed_meter = true;
            for window in [usage.five_hour.as_ref(), usage.weekly.as_ref()]
                .into_iter()
                .flatten()
            {
                if let Some(reset) = window.resets_at_secs
                    && reset > now_secs
                    && window.used.0 > 0
                {
                    next_replenish_at_secs =
                        Some(next_replenish_at_secs.map_or(reset, |cur| cur.min(reset)));
                }
            }
        }

        let remaining_bps = effective_remaining_bps(acc, now_secs);
        // Held and signed-out harnesses were skipped above. A pending limit
        // contributes zero even when its slot is parked.
        if remaining_bps > EXHAUSTED_REMAINING_BPS {
            let slot_state = ExclusiveSlotMeta::from_record(acc).map(|m| m.state);
            if slot_state == Some(ExclusiveSlotState::Parked) {
                parked_available_count = parked_available_count.saturating_add(1);
            } else {
                active_ready_count = active_ready_count.saturating_add(1);
            }
            standing_bps = remaining_bps;
            let micro = (i128::from(config.default_window_capacity_microfuel.max(0))
                * i128::from(remaining_bps))
                / 10_000;
            estimated_pool_remaining_microfuel =
                estimated_pool_remaining_microfuel.saturating_add(micro as i64);
        }
    }

    let total_standing = active_ready_count.saturating_add(parked_available_count);
    let last_standing_harness = total_standing == 1;

    // Sum scheduled Mission passes due before the next replenishment arrives.
    // When no reset timestamp is known yet, look ahead across one 5-hour horizon.
    let horizon_end = next_replenish_at_secs.unwrap_or_else(|| now_secs.saturating_add(5 * 3_600));
    let committed_mission_demand_microfuel = scheduled_missions
        .iter()
        .filter(|m| m.due_at_secs <= horizon_end && m.estimated_microfuel > 0)
        .fold(0i64, |acc, m| acc.saturating_add(m.estimated_microfuel));

    let reserve = config.interactive_reserve_microfuel.max(0);
    let required_with_margin = committed_mission_demand_microfuel
        .saturating_add(reserve)
        .saturating_add(config.safety_margin_microfuel.max(0));

    let (pressure, reason) = if total_standing == 0 {
        (
            FuelPressureBand::ProtectedReserve,
            "No ready or parked harness currently has headroom above the exhaustion floor.".into(),
        )
    } else if !saw_observed_meter {
        (
            FuelPressureBand::Abundant,
            "No meter readings observed yet; keeping normal routing until usage is measured."
                .into(),
        )
    } else if estimated_pool_remaining_microfuel <= reserve
        || (last_standing_harness && standing_bps <= config.last_harness_reserve_below_bps)
    {
        (
            FuelPressureBand::ProtectedReserve,
            "Holding remaining capacity on the last standing harness for interactive sessions until fuel resets."
                .into(),
        )
    } else if last_standing_harness
        && (estimated_pool_remaining_microfuel <= required_with_margin
            || standing_bps <= config.last_harness_conserve_below_bps)
    {
        (
            FuelPressureBand::Conserving,
            "One harness remains with headroom before the next reset; stepping routine and complex work down to mid-tier models."
                .into(),
        )
    } else if estimated_pool_remaining_microfuel <= required_with_margin {
        (
            FuelPressureBand::Conserving,
            "Pool headroom is nearing scheduled Mission demand plus interactive reserve; conserving fuel with mid-tier routing."
                .into(),
        )
    } else {
        (
            FuelPressureBand::Abundant,
            "Pool fuel headroom comfortably covers scheduled Missions and interactive reserve."
                .into(),
        )
    };

    let mut effective_work_class_caps = BTreeMap::new();
    for class in [WorkClass::Taste, WorkClass::Complex, WorkClass::Routine] {
        effective_work_class_caps.insert(
            work_class_key(class).to_string(),
            cap_tier_for_work_class(class, pressure),
        );
    }

    PoolFuelHorizon {
        provider: provider_filter,
        pressure,
        active_ready_count,
        parked_available_count,
        last_standing_harness,
        next_replenish_at_secs,
        estimated_pool_remaining_microfuel,
        committed_mission_demand_microfuel,
        interactive_reserve_microfuel: reserve,
        effective_work_class_caps,
        missions_admitted: pressure != FuelPressureBand::ProtectedReserve,
        reason,
    }
}

fn effective_remaining_bps(acc: &AccountRecord, now_secs: u64) -> u16 {
    if let AccountReadiness::Limited { resets_at_secs, .. } = &acc.readiness
        && !resets_at_secs.is_some_and(|r| r <= now_secs)
    {
        return 0;
    }
    let Some(usage) = &acc.usage else {
        // An active or parked harness without a fresh meter reading yet is assumed usable
        // rather than zero so new enrollments do not trip false reserve locks.
        return BasisPoints::FULL.0;
    };
    usage
        .five_hour
        .iter()
        .chain(&usage.weekly)
        .filter(|w| w.resets_at_secs.is_none_or(|reset| reset > now_secs))
        .map(|w| w.used.remaining())
        .min()
        .unwrap_or(BasisPoints::FULL.0)
}

const fn work_class_key(class: WorkClass) -> &'static str {
    match class {
        WorkClass::Taste => "taste",
        WorkClass::Complex => "complex",
        WorkClass::Routine => "routine",
    }
}

/// Maximum model tier admitted for `class` under `pressure`.
#[must_use]
pub const fn cap_tier_for_work_class(class: WorkClass, pressure: FuelPressureBand) -> ModelTier {
    match (pressure, class) {
        (FuelPressureBand::Abundant, _) => ModelTier::Frontier,
        (FuelPressureBand::Conserving, WorkClass::Taste) => ModelTier::Standard,
        (FuelPressureBand::Conserving, WorkClass::Complex) => ModelTier::Standard,
        (FuelPressureBand::Conserving, WorkClass::Routine) => ModelTier::Hydrogen,
        (FuelPressureBand::ProtectedReserve, _) => ModelTier::Hydrogen,
    }
}

/// Modulates a requested [`ModelTier`] under pool fuel pressure for automatic routing.
#[must_use]
pub const fn modulate_model_tier(requested: ModelTier, pressure: FuelPressureBand) -> ModelTier {
    match (pressure, requested) {
        (FuelPressureBand::Abundant, tier) => tier,
        (FuelPressureBand::Conserving, ModelTier::Frontier) => ModelTier::Standard,
        (FuelPressureBand::Conserving, tier) => tier,
        (FuelPressureBand::ProtectedReserve, _) => ModelTier::Hydrogen,
    }
}

/// Reorders or filters a family preference list under `pressure` so mid-tier or light
/// families run first when conserving fuel, while never returning an empty list when
/// `order` is non-empty.
#[must_use]
pub fn modulate_family_order(
    order: &[ModelFamily],
    class: WorkClass,
    pressure: FuelPressureBand,
) -> Vec<ModelFamily> {
    use ModelFamily::*;
    if pressure == FuelPressureBand::Abundant || order.is_empty() {
        return order.to_vec();
    }
    let cap = cap_tier_for_work_class(class, pressure);
    let mut within_cap = Vec::with_capacity(order.len());
    for &family in order {
        if tier_rank(family.tier()) <= tier_rank(cap) {
            within_cap.push(family);
        }
    }
    // Each provider has a family under either cap. Keep the same providers
    // when every preferred family exceeds the cap.
    if within_cap.is_empty() {
        let fallbacks: &[ModelFamily] = if cap == ModelTier::Hydrogen {
            &[Hydrogen, Sonnet, Terra]
        } else {
            &[Neon, Opus, Sol, Hydrogen, Sonnet, Terra]
        };
        for &fallback in fallbacks {
            if order
                .iter()
                .any(|family| family.provider() == fallback.provider())
            {
                within_cap.push(fallback);
            }
        }
    }
    within_cap
}

const fn tier_rank(tier: ModelTier) -> u8 {
    match tier {
        ModelTier::Hydrogen => 0,
        ModelTier::Standard => 1,
        ModelTier::Frontier => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::{AccountId, QuotaWindow, UsageSnapshot};

    fn harness(
        id: &str,
        provider: ProviderKind,
        used_pct: u8,
        resets_at: Option<u64>,
        parked: bool,
    ) -> AccountRecord {
        let mut record = AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: if used_pct >= 100 {
                AccountReadiness::Limited {
                    resets_at_secs: resets_at,
                    reason: "limit".into(),
                }
            } else {
                AccountReadiness::Ready
            },
            usage: Some(UsageSnapshot {
                observed_at_secs: 1_000,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::from_percent(used_pct),
                    resets_at_secs: resets_at,
                    window_secs: 18_000,
                }),
                weekly: None,
                groups: vec![],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };
        if parked {
            ExclusiveSlotMeta {
                state: ExclusiveSlotState::Parked,
                email: Some(format!("{id}@example.com")),
                browser_profile: Some(id.into()),
                last_active_at_secs: None,
                last_switch_error: None,
            }
            .apply_to_record(&mut record);
        }
        record
    }

    #[test]
    fn only_meters_in_the_requested_pool_can_trigger_reserve_pressure() {
        let provider = ProviderKind::Claude;
        let mut new = harness("new", provider, 0, None, false);
        new.usage = None;
        let mut held = harness("held", provider, 90, Some(1_200), false);
        held.readiness = AccountReadiness::Held {
            reason: "pause".into(),
        };
        let mut out = harness("out", provider, 60, Some(1_100), false);
        out.readiness = AccountReadiness::SignedOut;
        let other = harness("other", ProviderKind::Codex, 80, Some(1_500), false);
        let config = FuelGovernorConfig {
            interactive_reserve_microfuel: i64::MAX,
            ..Default::default()
        };
        let pool = evaluate_pool_horizon(
            &[new, held, out, other],
            Some(provider),
            &[],
            &config,
            1_000,
        );
        assert_eq!(pool.active_ready_count, 1);
        assert_eq!(pool.next_replenish_at_secs, None);
        assert_eq!(pool.pressure, FuelPressureBand::Abundant);
    }

    #[test]
    fn a_reset_returns_only_the_capacity_the_other_window_leaves() {
        let provider = ProviderKind::Antigravity;
        let mut active = harness("active", provider, 95, Some(2_000), false);
        active.usage.as_mut().unwrap().weekly = Some(QuotaWindow {
            used: BasisPoints(9_000),
            resets_at_secs: Some(2_100),
            window_secs: 604_800,
        });
        let parked = harness("parked", provider, 100, Some(2_000), true);
        let demand = |due_at_secs: u64| ScheduledMissionDemand {
            mission_id: due_at_secs.to_string(),
            due_at_secs,
            estimated_microfuel: 70_000_000,
            work_class: WorkClass::Complex,
        };
        let pool = [active, parked];
        let forecast = |now| {
            evaluate_pool_horizon(
                &pool,
                None,
                &[demand(2_100), demand(2_101)],
                &FuelGovernorConfig::default(),
                now,
            )
        };
        let before = forecast(1_999);
        assert_eq!(before.next_replenish_at_secs, Some(2_000));
        assert_eq!(before.estimated_pool_remaining_microfuel, 0);
        assert_eq!(before.committed_mission_demand_microfuel, 0);
        assert!(!before.missions_admitted);
        let first = forecast(2_000);
        assert_eq!(
            (first.active_ready_count, first.parked_available_count),
            (1, 1)
        );
        assert_eq!(first.next_replenish_at_secs, Some(2_100));
        assert_eq!(first.committed_mission_demand_microfuel, 70_000_000);
        assert_eq!(first.estimated_pool_remaining_microfuel, 110_000_000);
        assert_eq!(first.pressure, FuelPressureBand::Conserving);
        let both = forecast(2_100);
        assert_eq!(both.estimated_pool_remaining_microfuel, 200_000_000);
        assert_eq!(both.pressure, FuelPressureBand::Abundant);
    }

    #[test]
    fn automatic_routing_caps_every_requested_tier() {
        use FuelPressureBand::*;
        use ModelTier::{Frontier, Hydrogen, Standard};
        let tiers = [Frontier, Standard, Hydrogen];
        for (pressure, expected) in [
            (Abundant, tiers),
            (Conserving, [Standard, Standard, Hydrogen]),
            (ProtectedReserve, [Hydrogen; 3]),
        ] {
            assert_eq!(
                tiers.map(|tier| modulate_model_tier(tier, pressure)),
                expected
            );
        }
    }

    #[test]
    fn lighter_fallbacks_keep_the_requested_provider() {
        use FuelPressureBand::*;
        use ModelFamily::*;
        for (high, medium, low) in [
            (Fable, Opus, Sonnet),
            (Astra, Sol, Terra),
            (Carbon, Neon, Hydrogen),
        ] {
            let order = |pressure| modulate_family_order(&[high], WorkClass::Complex, pressure);
            assert_eq!(order(Abundant), [high]);
            assert_eq!(order(Conserving), [medium, low]);
            assert_eq!(order(ProtectedReserve), [low]);
        }
        assert!(modulate_family_order(&[], WorkClass::Taste, Conserving).is_empty());
    }

    #[test]
    fn burning_first_harness_stays_abundant_while_parked_harness_is_full() {
        let h1 = harness(
            "antigravity:a",
            ProviderKind::Antigravity,
            85,
            Some(5_000),
            false,
        );
        let h2 = harness("antigravity:b", ProviderKind::Antigravity, 0, None, true);
        let horizon = evaluate_pool_horizon(
            &[h1, h2],
            Some(ProviderKind::Antigravity),
            &[],
            &FuelGovernorConfig::default(),
            1_000,
        );
        assert_eq!(horizon.pressure, FuelPressureBand::Abundant);
        assert!(!horizon.last_standing_harness);
        assert_eq!(horizon.active_ready_count, 1);
        assert_eq!(horizon.parked_available_count, 1);
        assert!(horizon.missions_admitted);
    }

    #[test]
    fn last_standing_harness_conserves_then_protects_reserve() {
        let spent = harness(
            "antigravity:a",
            ProviderKind::Antigravity,
            100,
            Some(6_000),
            false,
        );
        let last_mid = harness(
            "antigravity:b",
            ProviderKind::Antigravity,
            65,
            Some(9_000),
            false,
        );
        let missions = vec![ScheduledMissionDemand {
            mission_id: "m1".into(),
            due_at_secs: 3_000,
            estimated_microfuel: 20_000_000,
            work_class: WorkClass::Routine,
        }];
        let conserving = evaluate_pool_horizon(
            &[spent.clone(), last_mid],
            Some(ProviderKind::Antigravity),
            &missions,
            &FuelGovernorConfig::default(),
            1_000,
        );
        assert_eq!(conserving.pressure, FuelPressureBand::Conserving);
        assert!(conserving.last_standing_harness);
        assert_eq!(conserving.next_replenish_at_secs, Some(6_000));
        assert!(conserving.missions_admitted);

        let last_low = harness(
            "antigravity:b",
            ProviderKind::Antigravity,
            90,
            Some(9_000),
            false,
        );
        let protected = evaluate_pool_horizon(
            &[spent, last_low],
            Some(ProviderKind::Antigravity),
            &missions,
            &FuelGovernorConfig::default(),
            1_000,
        );
        assert_eq!(protected.pressure, FuelPressureBand::ProtectedReserve);
        assert!(!protected.missions_admitted);
    }

    #[test]
    fn modulate_family_order_steps_down_frontier_when_conserving() {
        use ModelFamily::*;
        let order = vec![Fable, Astra, Carbon, Opus, Neon, Sol];
        let conserving =
            modulate_family_order(&order, WorkClass::Complex, FuelPressureBand::Conserving);
        assert_eq!(conserving, vec![Opus, Neon, Sol]);

        let routine =
            modulate_family_order(&order, WorkClass::Routine, FuelPressureBand::Conserving);
        assert!(routine.iter().all(|f| f.tier() == ModelTier::Hydrogen));
    }

    proptest! {
        #[test]
        fn lower_remaining_fuel_never_relaxes_pressure(
            used_a in 0u8..=95,
            extra_used in 0u8..=50,
            demand in 0i64..200_000_000,
        ) {
            let used_b = used_a.saturating_add(extra_used).min(100);
            let h_more = harness("antigravity:only", ProviderKind::Antigravity, used_a, Some(5_000), false);
            let h_less = harness("antigravity:only", ProviderKind::Antigravity, used_b, Some(5_000), false);
            let missions = vec![ScheduledMissionDemand {
                mission_id: "m".into(),
                due_at_secs: 2_000,
                estimated_microfuel: demand,
                work_class: WorkClass::Complex,
            }];
            let cfg = FuelGovernorConfig::default();
            let p_more = evaluate_pool_horizon(&[h_more], None, &missions, &cfg, 1_000).pressure;
            let p_less = evaluate_pool_horizon(&[h_less], None, &missions, &cfg, 1_000).pressure;
            prop_assert!(p_less >= p_more);
        }
    }
}
