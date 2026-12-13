// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{OwnedTask, SurfaceError, invalid, runtime, transport::Endpoint};
use vapor_proto::fuel_views::*;

#[uniffi::export]
pub async fn read_reviewed_fuel(
    endpoint: String,
    profile_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    if profile_json.len() > 4096 {
        return Err(invalid("Invalid Fuel profile"));
    }
    let p: FuelViewProfile =
        serde_json::from_slice(&profile_json).map_err(|_| invalid("Invalid Fuel profile"))?;
    if !p.valid() {
        return Err(invalid("Invalid Fuel profile"));
    }
    let target = Endpoint::view_reader(&endpoint, p.credential).map_err(invalid)?;
    read(target, p.host_id, p.grant_id).await
}

/// Read one financial projection with the signed-in phone's current membership.
/// A local display credential cannot select a relay or enter this constructor.
#[uniffi::export]
pub async fn read_paired_reviewed_fuel(
    device_credential: String,
    locator_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    use vapor_proto::session_views::PAIRED_ISSUER;
    if locator_json.len() > 4096 || !super::session_views::valid_device_bearer(&device_credential) {
        return Err(invalid("Invalid paired Fuel reader"));
    }
    let locator: PairedFuelLocator = serde_json::from_slice(&locator_json)
        .map_err(|_| invalid("Invalid paired Fuel locator"))?;
    if !locator.valid() {
        return Err(invalid("Invalid paired Fuel locator"));
    }
    let target = Endpoint::new(PAIRED_ISSUER, true, Some(device_credential)).map_err(invalid)?;
    read(target, locator.host_id, locator.grant_id).await
}

async fn read(
    target: Endpoint,
    host_id: String,
    grant_id: String,
) -> Result<Vec<u8>, SurfaceError> {
    let request = ReadFuelWindow {
        query: FuelQuery::Window,
        host_id,
        grant_id,
    };
    let body = serde_json::to_vec(&request).map_err(|_| invalid("Invalid Fuel request"))?;
    let mut job = OwnedTask(runtime()?.spawn(async move {
        let reply = target
            .read_view(body)
            .await
            .map_err(|_| invalid("Fuel view unavailable"))?;
        if reply.status != 200 || reply.body.len() > 16 * 1024 {
            return Err(invalid("Fuel view unavailable"));
        }
        let series: FuelSeries =
            serde_json::from_slice(&reply.body).map_err(|_| invalid("Invalid Fuel series"))?;
        if !series.valid() {
            return Err(invalid("Invalid Fuel series"));
        }
        serde_json::to_vec(&series).map_err(|_| invalid("Invalid Fuel series"))
    }));
    (&mut job.0)
        .await
        .map_err(|_| invalid("Fuel view unavailable"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::session_views::{PAIRED_AUDIENCE, PAIRED_ISSUER};

    #[tokio::test]
    async fn paired_fuel_refuses_local_readers_sessions_locators_and_noncanonical_issuers() {
        let phone = format!("vpt_{}", "1".repeat(64));
        let locator = PairedFuelLocator {
            version: 1,
            issuer: PAIRED_ISSUER.into(),
            audience: PAIRED_FUEL_AUDIENCE.into(),
            host_id: "synthetic".into(),
            grant_id: format!("f-{}", "a".repeat(32)),
        };
        for other in [
            PairedFuelLocator {
                audience: PAIRED_AUDIENCE.into(),
                ..locator.clone()
            },
            PairedFuelLocator {
                issuer: "http://127.0.0.1".into(),
                ..locator.clone()
            },
            PairedFuelLocator {
                grant_id: format!("g-{}", "a".repeat(32)),
                ..locator.clone()
            },
        ] {
            assert!(
                read_paired_reviewed_fuel(phone.clone(), serde_json::to_vec(&other).unwrap())
                    .await
                    .is_err()
            );
        }
        let body = serde_json::to_vec(&locator).unwrap();
        for prefix in ["vapor-fuel-", "vapor-view-"] {
            assert!(
                read_paired_reviewed_fuel(format!("{prefix}{}", "1".repeat(64)), body.clone())
                    .await
                    .is_err()
            );
        }
    }
}
