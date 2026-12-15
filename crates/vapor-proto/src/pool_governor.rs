// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Wire types for exclusive host login slots, pool fuel horizons, and harness health telemetry.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{AccountId, AccountRecord, BasisPoints, ModelTier, ProviderKind};

/// Facet key holding exclusive-slot metadata on a harness record.
pub const EXCLUSIVE_SLOT_FACET: &str = "vapor-exclusive-slot";

/// Facet key holding a summarized health reading on a harness record.
pub const HEALTH_FACET: &str = "vapor-harness-health";

/// How many authenticated harnesses of a provider may run concurrently on one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderConcurrency {
    /// Each harness owns an isolated config directory and may run alongside peers.
    ConcurrentProfiles,
    /// The host holds a single shared login slot; switching requires signing out and back in.
    ExclusiveHostSlot,
}

/// Lifecycle state of one enrolled harness sharing a host-exclusive login slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusiveSlotState {
    /// Currently signed in on this host's shared login slot.
    Active,
    /// Registered and available to activate through its Vapor Browser profile.
    Parked,
    /// Slot transition is currently in flight on this host.
    Switching,
}

/// Metadata stored in `AccountRecord.facets[EXCLUSIVE_SLOT_FACET]` for exclusive-slot harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusiveSlotMeta {
    pub state: ExclusiveSlotState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_switch_error: Option<String>,
}

impl ExclusiveSlotMeta {
    /// Reads typed slot metadata from `record.facets`, if present and valid.
    #[must_use]
    pub fn from_record(record: &AccountRecord) -> Option<Self> {
        record
            .facets
            .get(EXCLUSIVE_SLOT_FACET)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Writes this metadata onto `record.facets`.
    pub fn apply_to_record(&self, record: &mut AccountRecord) {
        if let Ok(value) = serde_json::to_value(self) {
            record.facets.insert(EXCLUSIVE_SLOT_FACET.into(), value);
        }
    }

    /// Returns the Vapor Browser profile name used for signing into `record`.
    #[must_use]
    pub fn browser_profile_for(record: &AccountRecord) -> String {
        Self::from_record(record)
            .and_then(|meta| meta.browser_profile)
            .map(|profile| profile.trim().to_owned())
            .filter(|profile| !profile.is_empty())
            .unwrap_or_else(|| record.id.0.clone())
    }

    /// Returns the registered or observed email address for `record`, normalized to lowercase.
    #[must_use]
    pub fn email_for(record: &AccountRecord) -> Option<String> {
        if let Some(email) = Self::from_record(record)
            .and_then(|meta| meta.email)
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
        {
            return Some(email);
        }
        record
            .facets
            .get("vapor-native-login")
            .and_then(|v| v.get("email"))
            .and_then(|v| v.as_str())
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
    }
}

/// Strategy for distributing new sessions across healthy harnesses.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DrainStrategy {
    /// Prefer draining one active harness before touching reserve harnesses.
    #[default]
    SequentialDrain,
    /// Spread new sessions across healthy harnesses with fewest active sessions.
    Spread,
}

/// Pool-wide fuel conservation band governing model tiers and Mission admission.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FuelPressureBand {
    /// Pool headroom exceeds scheduled Mission demand plus interactive reserve and margin.
    #[default]
    Abundant,
    /// Entering the last standing harness or nearing committed demand plus reserve.
    Conserving,
    /// Remaining pool fuel is at or below the interactive reserve floor.
    ProtectedReserve,
}

/// Pool-wide fuel horizon snapshot computed across active and parked harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolFuelHorizon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    pub pressure: FuelPressureBand,
    pub active_ready_count: u32,
    pub parked_available_count: u32,
    pub last_standing_harness: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_replenish_at_secs: Option<u64>,
    pub estimated_pool_remaining_microfuel: i64,
    pub committed_mission_demand_microfuel: i64,
    pub interactive_reserve_microfuel: i64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effective_work_class_caps: BTreeMap<String, ModelTier>,
    pub missions_admitted: bool,
    pub reason: String,
}

/// Kind of per-harness reliability, responsiveness, or quota-yield observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessHealthEventKind {
    Attempt,
    TransientError,
    EarlyRateLimit,
    AuthFailure,
    Stall,
    LatencyMs,
    ResetObserved,
    EarnedReset,
    CooldownSecs,
    FuelMeasuredMicro,
}

impl HarnessHealthEventKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attempt => "attempt",
            Self::TransientError => "transient_error",
            Self::EarlyRateLimit => "early_rate_limit",
            Self::AuthFailure => "auth_failure",
            Self::Stall => "stall",
            Self::LatencyMs => "latency_ms",
            Self::ResetObserved => "reset_observed",
            Self::EarnedReset => "earned_reset",
            Self::CooldownSecs => "cooldown_secs",
            Self::FuelMeasuredMicro => "fuel_measured_micro",
        }
    }

    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "attempt" => Some(Self::Attempt),
            "transient_error" => Some(Self::TransientError),
            "early_rate_limit" => Some(Self::EarlyRateLimit),
            "auth_failure" => Some(Self::AuthFailure),
            "stall" => Some(Self::Stall),
            "latency_ms" => Some(Self::LatencyMs),
            "reset_observed" => Some(Self::ResetObserved),
            "earned_reset" => Some(Self::EarnedReset),
            "cooldown_secs" => Some(Self::CooldownSecs),
            "fuel_measured_micro" => Some(Self::FuelMeasuredMicro),
            _ => None,
        }
    }
}

/// Single timestamped health or quota-yield event for a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessHealthEvent {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub recorded_at_secs: u64,
    pub kind: HarnessHealthEventKind,
    #[serde(default)]
    pub value: i64,
}

/// Aggregated rolling-window (5m) and 7-day yield summary for one harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessHealthSummary {
    pub account_id: AccountId,
    pub label: String,
    pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_state: Option<ExclusiveSlotState>,
    pub attempts_5m: u32,
    pub transient_errors_5m: u32,
    pub early_rate_limits_5m: u32,
    pub auth_failures_5m: u32,
    pub stalls_5m: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_p50_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_p95_ms: Option<u32>,
    pub measured_fuel_7d_micro: i64,
    pub completed_attempts_7d: u32,
    pub resets_observed_7d: u32,
    pub earned_resets_7d: u32,
    pub cooldown_secs_7d: u64,
    pub health_score_bps: BasisPoints,
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe_attempt_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_consecutive_failures: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe_error: Option<String>,
}

/// Payload returned by `GET /v1/accounts/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthComparisonReport {
    pub generated_at_secs: u64,
    pub harnesses: Vec<HarnessHealthSummary>,
    pub pool_horizon: PoolFuelHorizon,
}

/// Request payload for `POST /v1/accounts/{id}/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordHealthSignalRequest {
    pub kind: HarnessHealthEventKind,
    #[serde(default)]
    pub value: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at_secs: Option<u64>,
}

/// Response payload for `POST /v1/accounts/{id}/activate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchSlotResponse {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub switched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_account_id: Option<AccountId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
