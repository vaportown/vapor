// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Spare capacity is an admission condition in addition to the Mission's fuel balance.
use super::*;
use vapor_proto::missions::SpareCapacity;
use vapor_proto::{AccountId, LeaseToken};

fn fits(report: &Value, policy: &SpareCapacity, observed: u64, now: u64) -> bool {
    if report["has_reference_price"] != true
        || report["fit"] != "yes"
        || report["conflicting_observations"].as_u64() != Some(0)
    {
        return false;
    }
    let Some(buckets) = report["buckets"].as_array() else {
        return false;
    };
    let mut expiring = false;
    for bucket in buckets
        .iter()
        .filter(|b| b["historical_plan"] != true && b["model_scope"] != "inapplicable")
    {
        if bucket["fit"] != "yes"
            || bucket["stale"] != false
            || bucket["observed_at"].as_u64() != Some(observed)
        {
            return false;
        }
        let Some(reset) = bucket["resets_at"].as_u64().filter(|r| *r > now) else {
            return false;
        };
        expiring |= reset - now <= policy.within_secs
            && bucket["reset_before_exhaustion_at_recent_pace"] == true;
    }
    expiring
}

pub(super) async fn permitted(
    state: &DaemonState,
    run: &StoredMissionRun,
    account: &AccountId,
    model: &str,
    token: Option<LeaseToken>,
) -> Result<bool, String> {
    let Some(policy) = &run.admission.brief.spare_capacity else {
        return Ok(true);
    };
    let Some((key, observed)) = state.mission_capacity_binding(account, token).await else {
        return Ok(false);
    };
    let Some(path) = crate::trail::executable() else {
        return Ok(false);
    };
    let Some(budget) = run
        .run
        .reserved_microfuel
        .checked_add(policy.interactive_reserve_microfuel)
        .filter(|n| *n <= 1i64 << 52)
    else {
        return Ok(false);
    };
    let Some(report) =
        crate::trail::forecast(&path, &key, Some(budget as f64 / 1e6), Some(model)).await
    else {
        return Ok(false);
    };
    if !fits(&report, policy, observed, DaemonState::now_secs())
        || state.mission_capacity_binding(account, token).await != Some((key.clone(), observed))
    {
        return Ok(false);
    }
    state
        .vapor_store()
        .map_err(|e| e.to_string())?
        .mission_hold_capacity(&state.host_id().0, &run.run.id, &key, observed)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    capability: String,
    lease: LeaseToken,
    model: String,
}

pub(super) async fn lease(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(body): PrivateJson<Check>,
) -> Result<Json<bool>, ApiError> {
    let run = authorize(&state, &id, &body.capability)?;
    let Some(binding) = state.trail_lease_binding(body.lease).await else {
        return Ok(Json(false));
    };
    if binding.session_id.0 != id
        || vapor_providers::mission_routing::forecast_model(binding.provider, &body.model).is_none()
    {
        return Ok(Json(false));
    }
    let snapshot = state.snapshot().await;
    let Some(lease) = snapshot.leases.iter().find(|l| l.token == body.lease) else {
        return Ok(Json(false));
    };
    let permission = permitted(
        &state,
        &run,
        &lease.account_id,
        &body.model,
        Some(lease.token),
    )
    .await
    .map_err(conflict)?;
    Ok(Json(
        permission
            && state
                .trail_lease_binding(body.lease)
                .await
                .as_ref()
                .is_some_and(|current| {
                    current.account == binding.account
                        && current.profile_key == binding.profile_key
                        && current.observed_at == binding.observed_at
                }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_expiring_window_and_all_budgets_must_fit_the_verified_meter() {
        let policy = SpareCapacity {
            interactive_reserve_microfuel: 20_000_000,
            within_secs: 150,
        };
        let bucket = json!({"fit":"yes","resets_at":200,"observed_at":95,"stale":false,"model_scope":"applicable","reset_before_exhaustion_at_recent_pace":true});
        let mut report = json!({"fit":"yes","has_reference_price":true,"conflicting_observations":0,"buckets":[bucket,bucket]});
        assert!(fits(&report, &policy, 95, 100));
        assert!(!fits(&report, &policy, 94, 100));
        assert!(!fits(&report, &policy, 95, 200));
        report["buckets"][1]["fit"] = json!("unknown");
        assert!(!fits(&report, &policy, 95, 100));
    }
}
