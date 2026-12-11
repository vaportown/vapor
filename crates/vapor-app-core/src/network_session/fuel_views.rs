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
    let request = ReadFuelWindow {
        query: FuelQuery::Window,
        host_id: p.host_id,
        grant_id: p.grant_id,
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
