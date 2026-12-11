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
    let mut remaining_bps_on_standing: Vec<u16> = Vec::new();
    let mut saw_observed_meter = false;

    for acc in accounts {
        if let Some(provider) = provider_filter
            && acc.provider != provider
        {
            continue;
        }
        if matches!(
            acc.readiness,
            AccountReadiness::Held { .. } | AccountReadiness::SignedOut
        ) {
            continue;
        }
        if acc.usage.is_some() || matches!(acc.readiness, AccountReadiness::Limited { .. }) {
            saw_observed_meter = true;
        }

        // Collect earliest future reset timestamp from limited or partially used harnesses.
        if let AccountReadiness::Limited {
            resets_at_secs: Some(reset),
            ..
        } = &acc.readiness
            && *reset > now_secs
        {
            next_replenish_at_secs =
                Some(next_replenish_at_secs.map_or(*reset, |cur| cur.min(*reset)));
        }
        if let Some(usage) = &acc.usage {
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
        let slot_state = ExclusiveSlotMeta::from_record(acc).map(|m| m.state);
        let has_headroom = remaining_bps > EXHAUSTED_REMAINING_BPS
            && (acc.readiness == AccountReadiness::Ready
                || slot_state == Some(ExclusiveSlotState::Parked)
                || matches!(
                    acc.readiness,
                    AccountReadiness::Limited {
                        resets_at_secs: Some(reset),
                        ..
                    } if reset <= now_secs
                ));

        if has_headroom {
            if slot_state == Some(ExclusiveSlotState::Parked) {
                parked_available_count = parked_available_count.saturating_add(1);
            } else {
                active_ready_count = active_ready_count.saturating_add(1);
            }
            remaining_bps_on_standing.push(remaining_bps);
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
        || (last_standing_harness
            && remaining_bps_on_standing
                .first()
                .is_some_and(|bps| *bps <= config.last_harness_reserve_below_bps))
    {
        (
            FuelPressureBand::ProtectedReserve,
            "Holding remaining capacity on the last standing harness for interactive sessions until fuel resets."
                .into(),
        )
    } else if last_standing_harness
        && (estimated_pool_remaining_microfuel <= required_with_margin
            || remaining_bps_on_standing
                .first()
                .is_some_and(|bps| *bps <= config.last_harness_conserve_below_bps))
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
    let rem_5h = usage.five_hour.as_ref().map(|w| {
        if w.resets_at_secs.is_some_and(|r| r <= now_secs) {
            BasisPoints::FULL.0
        } else {
            w.used.remaining()
        }
    });
    let rem_weekly = usage.weekly.as_ref().map(|w| {
        if w.resets_at_secs.is_some_and(|r| r <= now_secs) {
            BasisPoints::FULL.0
        } else {
            w.used.remaining()
        }
    });
    match (rem_5h, rem_weekly) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => BasisPoints::FULL.0,
    }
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
    // Append lighter fallback families when none of the owner's preferred families sit at
    // or below the cap, keeping the owner's chosen providers first.
    if within_cap.is_empty() {
        let preferred_providers: Vec<ProviderKind> = order.iter().map(|f| f.provider()).collect();
        for fallback in default_conservation_families(cap) {
            if preferred_providers.contains(&fallback.provider()) {
                within_cap.push(*fallback);
            }
        }
        if within_cap.is_empty() {
            for fallback in default_conservation_families(cap) {
                within_cap.push(*fallback);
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

const fn default_conservation_families(cap: ModelTier) -> &'static [ModelFamily] {
    use ModelFamily::*;
    match cap {
        ModelTier::Hydrogen => &[Hydrogen, Sonnet, Terra],
        ModelTier::Standard => &[Neon, Opus, Sol, Hydrogen, Sonnet, Terra],
        ModelTier::Frontier => &[Fable, Astra, Carbon, Opus, Neon, Sol],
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
