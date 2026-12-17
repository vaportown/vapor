// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Admit only this authenticated phone's exchange on the current issuer
//! connection. The wrapper obtains an independent fresh check before delivery.

use super::{
    CloudConfig, DaemonState, RelayConfig, current_issuer, notifications::exchange_id, pairing,
    same_link,
};
use crate::session_approval::input::phone::{self, Operation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::{Duration, Instant};
use vapor_proto::{
    session_input::paired::{Locator, Submission},
    session_views::{
        opaque_id,
        paired::{PairedSessionAudience, device_identifier},
    },
};

const BASE: &str = "/api/relay/v2/paired-session-input";

pub(crate) struct Verified {
    pub(crate) who: PairedSessionAudience,
    cloud: CloudConfig,
    start: Instant,
}

impl Verified {
    pub(crate) fn current(&self, state: &DaemonState) -> bool {
        self.start.elapsed() < Duration::from_secs(4)
            && pairing(state).as_ref() == Some(&self.cloud)
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.who == other.who && self.cloud == other.cloud
    }
}

async fn linked(state: &DaemonState) -> Option<CloudConfig> {
    let state = state.clone();
    crate::blocking::run(move || pairing(&state))
        .await
        .ok()
        .flatten()
}

pub(crate) async fn recipient(state: &DaemonState, device: &str) -> Option<Verified> {
    let host = state.host_id().0.as_str();
    if !device_identifier(host) || !device_identifier(device) {
        return None;
    }
    let cloud = linked(state).await?;
    let path = format!("{BASE}/recipient?host_id={host}&device_id={device}");
    let start = Instant::now();
    let raw = tokio::time::timeout(Duration::from_secs(3), current_issuer(&cloud, &path, None))
        .await
        .ok()??;
    let who: PairedSessionAudience = serde_json::from_slice(&raw).ok()?;
    (who.valid_for_input()
        && who.host_id == host
        && who.device_id == device
        && Some(who.host_device_id.as_str()) == cloud.device_id.as_deref())
    .then_some(Verified { who, cloud, start })
}

#[derive(Deserialize)]
enum Type {
    #[serde(rename = "paired_session_input")]
    Input,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::relay) struct Incoming {
    #[serde(rename = "type")]
    _kind: Type,
    exchange_id: String,
    authority: PairedSessionAudience,
    locator: Locator,
    operation: WireOperation,
    #[serde(default, deserialize_with = "present")]
    request_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    submission: Option<Submission>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireOperation {
    Read,
    Send,
    Status,
    Cancel,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Claim {
    exchange_id: String,
    grant_id: String,
    request_id: String,
    operation: String,
}

#[derive(Deserialize)]
struct Accepted {
    authority: PairedSessionAudience,
    #[serde(flatten)]
    claim: Claim,
}

pub(super) async fn handle(state: &DaemonState, cfg: &RelayConfig, m: Incoming) -> Option<String> {
    if !exchange_id(&m.exchange_id)
        || !m.locator.matches(&m.authority)
        || m.locator.host_id != cfg.host_id
    {
        return None;
    }
    let cloud = linked(state).await?;
    if cloud.token != cfg.token
        || cloud.relay_url != cfg.relay_url
        || cloud.device_id.as_deref() != Some(m.authority.host_device_id.as_str())
    {
        return None;
    }
    let start = Instant::now();
    let (action, mutation) = match (m.operation, m.request_id, m.submission) {
        (WireOperation::Read, None, None) => (Operation::Read, None),
        (WireOperation::Status, Some(request_id), None) if opaque_id(&request_id, "") => {
            (Operation::Receipt(request_id, false), None)
        }
        (WireOperation::Cancel, Some(request_id), None) if opaque_id(&request_id, "") => (
            Operation::Receipt(request_id.clone(), true),
            Some(("cancel", request_id)),
        ),
        (WireOperation::Send, None, Some(submission)) if submission.valid() => {
            let request_id = submission.request_id.clone();
            (Operation::Send(submission), Some(("send", request_id)))
        }
        _ => return None,
    };
    if let Some((operation, request_id)) = mutation {
        let claim = Claim {
            exchange_id: m.exchange_id.clone(),
            grant_id: m.locator.grant_id.clone(),
            request_id,
            operation: operation.into(),
        };
        let raw = tokio::time::timeout(
            Duration::from_secs(3),
            current_issuer(
                &cloud,
                &format!("{BASE}/claim"),
                Some(serde_json::to_vec(&claim).ok()?),
            ),
        )
        .await
        .ok()??;
        let accepted: Accepted = serde_json::from_slice(&raw).ok()?;
        if accepted.authority != m.authority || accepted.claim != claim {
            return None;
        }
    }
    let verified = Verified {
        who: m.authority,
        cloud,
        start,
    };
    let (state, cfg) = (state.clone(), cfg.clone());
    let result = crate::blocking::run(move || {
        let device = verified.who.host_device_id.clone();
        let response = phone::perform(&state, m.locator, action, verified).ok()?;
        same_link(&state, &cfg, Some(&device)).then_some(response)
    })
    .await
    .ok()
    .flatten();
    let result = if let Some(reply) = result {
        let raw = axum::body::to_bytes(reply.into_body(), 4096).await.ok()?;
        serde_json::from_slice::<serde_json::Value>(&raw).ok()
    } else {
        None
    };
    serde_json::to_string(
        &json!({"type":"paired_session_input_result","exchange_id":m.exchange_id,"result":result}),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::session_input::paired::AUDIENCE;
    use vapor_proto::session_views::{PAIRED_AUDIENCE, PAIRED_ISSUER};
    #[test]
    fn input_frames_are_typed_and_do_not_inherit_read_access() {
        let mut frame = json!({
            "type":"paired_session_input","operation":"send",
            "exchange_id":"01234567-89ab-cdef-0123-456789abcdef",
            "authority":{"issuer":PAIRED_ISSUER,"audience":AUDIENCE,"host_id":"mac1","device_id":"phone",
                "account_id":"fixture","host_device_id":"computer"},
            "locator":{"version":1,"issuer":PAIRED_ISSUER,"audience":AUDIENCE,"host_id":"mac1","device_id":"phone",
              "grant_id":format!("i-{}","1".repeat(32)),"view_id":format!("g-{}","2".repeat(32)),
              "row_id":format!("r-{}","3".repeat(32))},
            "submission":{"request_id":"4".repeat(32),"text":"Use the smaller file.","timing":"queue","prompt_revision":0}
        });
        let msg: Incoming = serde_json::from_value(frame.clone()).unwrap();
        assert!(msg.locator.matches(&msg.authority));
        assert!(msg.submission.unwrap().valid());
        let accepted:Accepted=serde_json::from_value(json!({"authority":frame["authority"],"exchange_id":frame["exchange_id"],
            "operation":"send","grant_id":frame["locator"]["grant_id"],"request_id":frame["submission"]["request_id"]})).unwrap();
        assert_eq!(accepted.claim.operation, "send");
        frame["authority"]["audience"] = json!(PAIRED_AUDIENCE);
        let read: Incoming = serde_json::from_value(frame.clone()).unwrap();
        assert!(!read.locator.matches(&read.authority));
        frame["request_id"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Incoming>(frame.clone()).is_err());
        frame.as_object_mut().unwrap().remove("request_id");
        frame["operation"] = json!("approve");
        assert!(serde_json::from_value::<Incoming>(frame.clone()).is_err());
        frame["operation"] = json!("send");
        frame["subject"] = json!("replacement");
        assert!(serde_json::from_value::<Incoming>(frame).is_err());
    }
}
