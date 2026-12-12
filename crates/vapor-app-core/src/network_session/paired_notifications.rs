// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    OwnedTask, SurfaceError, invalid, runtime, session_views::valid_device_bearer,
    transport::Endpoint,
};
use serde_json::json;
use vapor_proto::session_views::{PAIRED_ISSUER, opaque_id};
use vapor_store::notifications::paired::wire::{Locator, PhoneForm, Receipt, Submission};

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Show,
    Answer,
    Receipt,
}
impl Operation {
    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Show => "/api/relay/v2/paired-notifications/show",
            Self::Answer => "/api/relay/v2/paired-notifications/answer",
            Self::Receipt => "/api/relay/v2/paired-notifications/receipt",
        }
    }
    pub(super) fn limit(self) -> u32 {
        match self {
            Self::Show => 96 * 1024,
            Self::Answer | Self::Receipt => 512,
        }
    }
}

fn locator(raw: &[u8], credential: &str) -> Result<Locator, SurfaceError> {
    if raw.len() > 4096 || !valid_device_bearer(credential) {
        return Err(invalid("Invalid paired notification"));
    }
    serde_json::from_slice::<Locator>(raw)
        .ok()
        .filter(Locator::valid)
        .ok_or_else(|| invalid("Invalid paired notification"))
}

async fn fetch(
    op: Operation,
    credential: String,
    loc: Locator,
    body: serde_json::Value,
    expected: Option<String>,
) -> Result<Vec<u8>, SurfaceError> {
    let target = Endpoint::new(PAIRED_ISSUER, true, Some(credential))
        .map_err(|_| invalid("Invalid paired endpoint"))?;
    let body =
        serde_json::to_vec(&body).map_err(|_| invalid("Invalid paired notification request"))?;
    let mut job = OwnedTask(runtime()?.spawn(async move {
        let unavailable = || invalid("Paired notification unavailable");
        let reply = target
            .paired_notification(op, body)
            .await
            .map_err(|_| unavailable())?;
        if reply.status != 200 || reply.body.len() > op.limit() as usize {
            return Err(unavailable());
        }
        if let Some(id) = expected {
            let receipt: Receipt =
                serde_json::from_slice(&reply.body).map_err(|_| unavailable())?;
            if receipt.request_id != id {
                return Err(unavailable());
            }
            serde_json::to_vec(&receipt).map_err(|_| unavailable())
        } else {
            let form: PhoneForm = serde_json::from_slice(&reply.body).map_err(|_| unavailable())?;
            if !form.matches(&loc) {
                return Err(unavailable());
            }
            serde_json::to_vec(&form).map_err(|_| unavailable())
        }
    }));
    (&mut job.0)
        .await
        .map_err(|_| invalid("Paired notification unavailable"))?
}

#[uniffi::export]
pub async fn show_paired_notification(
    device_credential: String,
    locator_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    let loc = locator(&locator_json, &device_credential)?;
    let body = json!({"locator":loc});
    fetch(Operation::Show, device_credential, loc, body, None).await
}

#[uniffi::export]
pub async fn answer_paired_notification(
    device_credential: String,
    locator_json: Vec<u8>,
    submission_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    let loc = locator(&locator_json, &device_credential)?;
    if submission_json.len() > 24 * 1024 {
        return Err(invalid("Invalid paired notification answer"));
    }
    let item: Submission = serde_json::from_slice(&submission_json)
        .map_err(|_| invalid("Invalid paired notification answer"))?;
    if !item.matches(&loc) {
        return Err(invalid("Invalid paired notification answer"));
    }
    let body = json!({"locator":loc,"submission":item});
    fetch(
        Operation::Answer,
        device_credential,
        loc,
        body,
        Some(item.request_id),
    )
    .await
}

#[uniffi::export]
pub async fn paired_notification_receipt(
    device_credential: String,
    locator_json: Vec<u8>,
    request_id: String,
) -> Result<Vec<u8>, SurfaceError> {
    let loc = locator(&locator_json, &device_credential)?;
    if !opaque_id(&request_id, "") {
        return Err(invalid("Invalid paired receipt"));
    }
    let body = json!({"locator":loc,"request_id":request_id});
    fetch(
        Operation::Receipt,
        device_credential,
        loc,
        body,
        Some(request_id),
    )
    .await
}
