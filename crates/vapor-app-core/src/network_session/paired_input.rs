// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One authenticated phone exchange. A locator is public and cannot choose an
//! endpoint. A timeout after send or cancel requires a separate receipt check.
use super::{
    OwnedTask, SurfaceError, invalid, runtime, session_views::valid_device_bearer,
    transport::Endpoint,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};
use vapor_proto::{
    selection_effects::request_id,
    session_input::{
        Phase, Receipt, Timing,
        paired::{Form, LIFETIME, Locator, Submission},
    },
    session_views::PAIRED_ISSUER,
};

pub(super) enum Operation {
    Read,
    Send(Submission),
    Status(String),
    Cancel(String),
}

fn unavailable() -> SurfaceError {
    invalid("Paired session input unavailable")
}

impl Operation {
    pub(super) fn path(&self) -> &'static str {
        match self {
            Self::Read => "/api/relay/v2/paired-session-input/read",
            Self::Send(_) => "/api/relay/v2/paired-session-input/send",
            Self::Status(_) => "/api/relay/v2/paired-session-input/status",
            Self::Cancel(_) => "/api/relay/v2/paired-session-input/cancel",
        }
    }

    pub(super) fn limit(&self) -> u32 {
        if matches!(self, Self::Read) {
            4096
        } else {
            512
        }
    }

    fn body(&self, locator: &Locator) -> Result<Vec<u8>, SurfaceError> {
        let value = match self {
            Self::Read => json!({"locator":locator}),
            Self::Send(item) if item.valid() => json!({"locator":locator, "submission":item}),
            Self::Status(id) | Self::Cancel(id) if request_id(id) => {
                json!({"locator":locator, "request_id":id})
            }
            _ => return Err(unavailable()),
        };
        serde_json::to_vec(&value).map_err(|_| unavailable())
    }

    fn project(&self, locator: &Locator, body: &[u8], now: u64) -> Result<Vec<u8>, SurfaceError> {
        if body.len() > self.limit() as usize {
            return Err(unavailable());
        }
        let expected = match self {
            Self::Read => {
                let form: Form = serde_json::from_slice(body).map_err(|_| unavailable())?;
                if !form.matches(locator)
                    || form.expires_at <= now
                    || form.expires_at > now.saturating_add(LIFETIME)
                {
                    return Err(unavailable());
                }
                return serde_json::to_vec(&form).map_err(|_| unavailable());
            }
            Self::Send(item) => &item.request_id,
            Self::Status(id) | Self::Cancel(id) => id,
        };
        let receipt: Receipt = serde_json::from_slice(body).map_err(|_| unavailable())?;
        if receipt.request_id != *expected
            || (receipt.phase == Phase::Queued
                && matches!(self, Self::Send(item) if item.timing == Timing::Steer))
        {
            return Err(unavailable());
        }
        serde_json::to_vec(&receipt).map_err(|_| unavailable())
    }
}

fn parse(raw: &[u8], credential: &str) -> Result<Locator, SurfaceError> {
    if raw.len() > 4096 || !valid_device_bearer(credential) {
        return Err(unavailable());
    }
    serde_json::from_slice::<Locator>(raw)
        .ok()
        .filter(Locator::valid)
        .ok_or_else(unavailable)
}

async fn exchange(
    credential: String,
    locator: Vec<u8>,
    operation: Operation,
) -> Result<Vec<u8>, SurfaceError> {
    let loc = parse(&locator, &credential)?;
    let body = operation.body(&loc)?;
    let target = Endpoint::new(PAIRED_ISSUER, true, Some(credential)).map_err(|_| unavailable())?;
    let mut job = OwnedTask(runtime()?.spawn(async move {
        let reply = target
            .paired_input(&operation, body)
            .await
            .map_err(|_| unavailable())?;
        if reply.status != 200 {
            return Err(unavailable());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| unavailable())?
            .as_secs();
        operation.project(&loc, &reply.body, now)
    }));
    (&mut job.0).await.map_err(|_| unavailable())?
}

#[uniffi::export]
pub async fn read_paired_session_input(
    device_credential: String,
    locator_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    exchange(device_credential, locator_json, Operation::Read).await
}

#[uniffi::export]
pub async fn send_paired_session_input(
    device_credential: String,
    locator_json: Vec<u8>,
    submission_json: Vec<u8>,
) -> Result<Vec<u8>, SurfaceError> {
    if submission_json.len() > 4096 {
        return Err(unavailable());
    }
    let input = serde_json::from_slice(&submission_json).map_err(|_| unavailable())?;
    exchange(device_credential, locator_json, Operation::Send(input)).await
}

#[uniffi::export]
pub async fn paired_session_input_status(
    device_credential: String,
    locator_json: Vec<u8>,
    request_id: String,
) -> Result<Vec<u8>, SurfaceError> {
    exchange(
        device_credential,
        locator_json,
        Operation::Status(request_id),
    )
    .await
}

#[uniffi::export]
pub async fn cancel_paired_session_input(
    device_credential: String,
    locator_json: Vec<u8>,
    request_id: String,
) -> Result<Vec<u8>, SurfaceError> {
    exchange(
        device_credential,
        locator_json,
        Operation::Cancel(request_id),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::session_input::paired::AUDIENCE;

    fn locator() -> Locator {
        Locator {
            version: 1,
            issuer: PAIRED_ISSUER.into(),
            audience: AUDIENCE.into(),
            host_id: "machine".into(),
            device_id: "phone".into(),
            grant_id: format!("i-{}", "1".repeat(32)),
            view_id: format!("g-{}", "2".repeat(32)),
            row_id: format!("r-{}", "3".repeat(32)),
        }
    }

    #[test]
    fn requires_input_audience_device_sign_in_and_exact_live_row() {
        let loc = locator();
        let auth = format!("vpt_{}", "a".repeat(64));
        let data = serde_json::to_vec(&loc).unwrap();
        assert_eq!(parse(&data, &auth).unwrap(), loc);
        assert!(parse(&data, "").is_err());
        assert!(parse(&[b'x'; 4097], &auth).is_err());
        let mut altered = json!(loc);
        altered["audience"] = json!("vapor.notifications.answer.paired.v1");
        assert!(parse(&serde_json::to_vec(&altered).unwrap(), &auth).is_err());
        let mut form = json!({"locator":loc, "actions":["steer"], "expires_at":301, "prompt_revision":0,
            "idle":false, "steer_turn":"4".repeat(32)});
        let read = |v: &serde_json::Value, now| {
            Operation::Read.project(&loc, &serde_json::to_vec(v).unwrap(), now)
        };
        assert!(read(&form, 1).is_ok());
        assert!(read(&form, 0).is_err());
        assert!(read(&form, 301).is_err());
        form["idle"] = json!(true);
        assert!(read(&form, 1).is_err());
        form["steer_turn"] = serde_json::Value::Null;
        assert!(read(&form, 1).is_err());
        form["steer_turn"] = json!("4".repeat(32));
        form["idle"] = json!(false);
        form["locator"]["row_id"] = json!(format!("r-{}", "7".repeat(32)));
        assert!(read(&form, 1).is_err());
    }

    #[test]
    fn sends_only_valid_text_and_separates_status_from_cancellation() {
        let loc = locator();
        let id = "a".repeat(32);
        let mut submission = Submission {
            request_id: id.clone(),
            timing: Timing::Steer,
            prompt_revision: 3,
            text: "Use the second file.".into(),
            steer_turn: None,
        };
        assert!(Operation::Send(submission.clone()).body(&loc).is_err());
        submission.steer_turn = Some("b".repeat(32));
        let send = Operation::Send(submission.clone());
        assert!(send.body(&loc).is_ok());
        let queued = serde_json::to_vec(&json!({"request_id":id,"phase":"queued"})).unwrap();
        assert!(send.project(&loc, &queued, 10).is_err());
        let mut null_turn = json!(submission);
        null_turn["timing"] = json!("queue");
        null_turn["steer_turn"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Submission>(null_turn).is_err());
        submission.text = "/quit".into();
        assert!(Operation::Send(submission).body(&loc).is_err());
        assert!(Operation::Cancel("short".into()).body(&loc).is_err());
        let status = Operation::Status(id.clone());
        let cancel = Operation::Cancel(id.clone());
        assert_ne!(cancel.path(), status.path());
        for op in [&status, &cancel] {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&op.body(&loc).unwrap()).unwrap(),
                json!({"locator":loc,"request_id":id})
            );
        }
        for op in [send, status, cancel] {
            let receipt = |v| op.project(&loc, &serde_json::to_vec(&v).unwrap(), 10);
            assert!(receipt(json!({"request_id":id,"phase":"outcome_unknown"})).is_ok());
            assert!(
                receipt(json!({"request_id":id,"phase":"submitted","text":"private"})).is_err()
            );
            assert!(receipt(json!({"request_id":"3".repeat(32),"phase":"submitted"})).is_err());
            assert!(op.project(&loc, &[b' '; 513], 10).is_err());
        }
    }
}
