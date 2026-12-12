// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::HostId;
use serde::{Deserialize, Serialize};

pub const MODEL_SELECTION_FEATURE: &str = "dispatch-model-selection";

/// A local client can recover one launch without guessing from the prompt.
pub const DISPATCH_RECEIPTS_FEATURE: &str = "local-dispatch-receipts-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct DispatchRequestId(String);

impl DispatchRequestId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for DispatchRequestId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() != 32
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("Use 32 lowercase hexadecimal digits for the dispatch request ID.");
        }
        Ok(Self(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReceiptAction {
    Start,
    /// Inspect a previous start. This action can never create a task.
    Check,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchReceipt {
    pub id: DispatchRequestId,
    pub action: ReceiptAction,
}

// An omitted field is the legacy route. A malformed or null receipt cannot opt out.
fn decode_receipt<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<DispatchReceipt>, D::Error> {
    DispatchReceipt::deserialize(d).map(Some)
}

/// A device's selection restricts both the initial launch and a later rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelChoice {
    Auto,
    Frontier,
    Standard,
    Light,
    Fable,
    Astra,
    Carbon,
    Opus,
    Neon,
    Sol,
    Sonnet,
    Terra,
    Hydrogen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchRoute {
    pub choice: ModelChoice,
    pub ultra: bool,
}

/// Constrained dispatch is a separate wire route. An older host must reject the
/// request before starting a session if it cannot enforce the requested mode.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutedDispatchRequest {
    pub prompt: String,
    pub project: Option<String>,
    pub cwd: Option<String>,
    pub host_id: Option<HostId>,
    pub route: DispatchRoute,
    #[serde(
        default,
        deserialize_with = "decode_receipt",
        skip_serializing_if = "Option::is_none"
    )]
    pub receipt: Option<DispatchReceipt>,
}

/// A reply names the request and action that produced it. Two separate launches
/// can have the same host, folder, and prompt. An unkeyed reply retains its shape.
#[derive(Debug, Serialize, Deserialize)]
pub struct RoutedDispatchResponse {
    pub task: crate::TaskRecord,
    #[serde(
        default,
        deserialize_with = "decode_receipt",
        skip_serializing_if = "Option::is_none"
    )]
    pub receipt: Option<DispatchReceipt>,
}

/// Both sides of a launch require an identifier they can use unchanged.
#[must_use]
pub fn usable_launch_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
}

impl crate::TaskRecord {
    /// A task row alone records an intent. A pane or a wrapper proves the launch.
    #[must_use]
    pub fn has_launch_evidence(&self) -> bool {
        usable_launch_id(&self.id)
            && (self.rex_block.as_deref().is_some_and(usable_launch_id)
                || self
                    .session_id
                    .as_ref()
                    .is_some_and(|id| usable_launch_id(&id.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, from_value, json};

    #[test]
    fn receipts_require_a_canonical_key_and_an_explicit_action() {
        let key = "0123456789abcdef0123456789abcdef";
        let mut body = json!({"prompt":"hello","route":{"choice":"auto","ultra":false}});
        let unkeyed: RoutedDispatchRequest = from_value(body.clone()).unwrap();
        assert!(
            serde_json::to_value(unkeyed)
                .unwrap()
                .get("receipt")
                .is_none()
        );
        for value in [
            Value::Null,
            json!({}),
            json!({"id":key}),
            json!({"id":key, "action":"other"}),
            json!({"id":key, "action":"start","more":true}),
            json!({"id":key.to_uppercase(),"action":"start"}),
            json!({"id":"short","action":"check"}),
        ] {
            body["receipt"] = value;
            assert!(from_value::<RoutedDispatchRequest>(body.clone()).is_err());
        }
        for action in ["start", "check"] {
            body["receipt"] = json!({"id":key,"action":action});
            let parsed: RoutedDispatchRequest = from_value(body.clone()).unwrap();
            assert_eq!(
                serde_json::to_value(parsed).unwrap()["receipt"],
                body["receipt"]
            );
        }
    }

    #[test]
    fn requires_explicit_route_and_never_ignores_unknown_overrides() {
        let body = json!({"prompt":"hello","route":{"choice":"terra","ultra":false}});
        let parsed: RoutedDispatchRequest = from_value(body.clone()).unwrap();
        assert_eq!(parsed.route.choice, ModelChoice::Terra);
        for route in [
            Value::Null,
            json!({"choice":"Terra","ultra":false}),
            json!({"choice":"auto"}),
            json!({"choice":"auto","ultra":false,"model":"other"}),
        ] {
            let mut invalid = body.clone();
            invalid["route"] = route;
            assert!(from_value::<RoutedDispatchRequest>(invalid).is_err());
        }
        let mut invalid = body;
        invalid["provider"] = json!("claude");
        assert!(from_value::<RoutedDispatchRequest>(invalid).is_err());
    }
}
