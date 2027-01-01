// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::home::{Effort, Family};
use crate::{HostId, ProviderKind};
use serde::{Deserialize, Serialize};

pub const MODEL_SELECTION_FEATURE: &str = "dispatch-model-selection";

/// A local client can recover one launch without guessing from the prompt.
pub const DISPATCH_RECEIPTS_FEATURE: &str = "local-dispatch-receipts-v1";

/// A local launch receipt can name the provider for the first client.
pub const PROVIDER_RECEIPTS_FEATURE: &str = "local-dispatch-provider-receipts-v1";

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
            return Err("Use 32 lowercase hexadecimal digits for the key of a start.");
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
    #[serde(deserialize_with = "decode_name")]
    pub action: ReceiptAction,
}

// A launch must use named fields. Serde also accepts positional arrays for
// structs and single-key objects for unit variants. Keep duplicate field
// detection by passing the original map directly to the derived visitor.
fn decode_object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a launch object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}

fn decode_name<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(serde::de::value::StringDeserializer::new(
        String::deserialize(d)?,
    ))
}

fn decode_receipt<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<DispatchReceipt>, D::Error> {
    decode_object(d).map(Some)
}

fn decode_provider<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ProviderKind>, D::Error> {
    decode_name(d).map(Some)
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
    Grok,
    Hydrogen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchRoute {
    #[serde(deserialize_with = "decode_name")]
    pub choice: ModelChoice,
    pub ultra: bool,
}

/// Constrained dispatch is a separate wire route. An older host must reject the
/// request before starting a session if it cannot enforce the requested mode.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RoutedDispatchRequest {
    pub prompt: String,
    pub project: Option<String>,
    pub cwd: Option<String>,
    pub host_id: Option<HostId>,
    pub route: DispatchRoute,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<DispatchReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
}

impl<'de> Deserialize<'de> for RoutedDispatchRequest {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            prompt: String,
            project: Option<String>,
            cwd: Option<String>,
            host_id: Option<HostId>,
            #[serde(deserialize_with = "decode_object")]
            route: DispatchRoute,
            #[serde(default, deserialize_with = "decode_receipt")]
            receipt: Option<DispatchReceipt>,
            #[serde(default, deserialize_with = "decode_provider")]
            provider: Option<ProviderKind>,
        }
        let Fields {
            prompt,
            project,
            cwd,
            host_id,
            route,
            receipt,
            provider,
        } = decode_object(d)?;
        if provider.is_some()
            && (receipt.is_none()
                || host_id.as_ref().is_none_or(|h| h.0.trim().is_empty())
                || route.choice != ModelChoice::Auto
                || route.ultra)
        {
            return Err(serde::de::Error::custom(
                "Choose a provider with a local launch receipt and Auto without Ultra.",
            ));
        }
        Ok(Self {
            prompt,
            project,
            cwd,
            host_id,
            route,
            receipt,
            provider,
        })
    }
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

/// What a session is meant to run. Only the person changes it.
///
/// A login that can't offer this runs something else for a while, and [`Launched`] says what.
/// This stays as it is, so the way back leads to the same model at the same level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub family: Family,
    /// A step from low to max. Absent when nobody chose one, or when the model sets its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Whether the agent splits large tasks among others without being asked. Absent when
    /// nobody chose, and then it doesn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ultra: Option<bool>,
    /// Codex keeps the turn open for long-running work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persistent: bool,
    /// The exact release, only when the person typed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

impl Started {
    pub const FACET: &str = "vapor.choice";

    /// Codex keeps two switches among its levels. Here they become switches.
    pub fn new(family: Family, effort: Option<Effort>) -> Self {
        Self {
            family,
            effort: match effort {
                Some(Effort::Ultra) => Some(Effort::Max),
                step => step.filter(|e| e.is_step()),
            },
            ultra: (effort == Some(Effort::Ultra)).then_some(true),
            persistent: effort == Some(Effort::Persistent),
            release: None,
        }
    }

    pub fn of(task: &crate::TaskRecord) -> Option<Self> {
        serde_json::from_value(task.facets.get(Self::FACET)?.clone()).ok()
    }

    /// The form of a choice in the record once the session's wrapper reports every change.
    #[must_use]
    pub fn kept_up(&self) -> serde_json::Value {
        let mut facet = serde_json::json!(self);
        facet["current"] = true.into();
        facet
    }

    /// Whether the record has every change of the person. Up to 0.8.0 it says only what the
    /// session was started with.
    #[must_use]
    pub fn is_kept_up(task: &crate::TaskRecord) -> bool {
        let facet = task.facets.get(Self::FACET);
        facet.is_some_and(|facet| facet["current"] == true)
    }

    /// The word that stands where the client keeps its levels. In Codex a switch takes the
    /// place of the level.
    pub fn word(&self) -> Option<Effort> {
        match self.family.client() {
            crate::home::Client::Codex if self.persistent => Some(Effort::Persistent),
            crate::home::Client::Codex if self.ultra == Some(true) => Some(Effort::Ultra),
            _ => self.effort,
        }
    }

    /// The picker shows Ultra separately and persistent in place of a level.
    pub fn choice_effort(&self) -> Option<Effort> {
        if self.persistent && self.family.client() == crate::home::Client::Codex {
            Some(Effort::Persistent)
        } else {
            self.effort
        }
    }

    /// `Opus high`, `Astra max with Ultra`, or only the model when it sets its own level.
    pub fn words(&self) -> String {
        let mut words = self.family.name().to_owned();
        if let Some(level) = self.choice_effort() {
            words.push(' ');
            words.push_str(level.name());
        }
        if self.ultra == Some(true) {
            words.push_str(" with Ultra");
        }
        words
    }
}

/// What the wrapper actually started. The request stays in [`Started`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launched {
    pub client: crate::home::Client,
    pub model: String,
    pub effort: Option<Effort>,
    pub changed: bool,
}

impl Launched {
    pub const FACET: &str = "vapor.launched";

    pub fn line(&self) -> String {
        let mut words = if self.changed {
            "Using ".to_owned()
        } else {
            String::new()
        };
        words.push_str(self.client.name());
        if !self.model.is_empty() {
            words.push(' ');
            words.push_str(&self.model);
        }
        if let Some(level) = self.effort {
            words.push(' ');
            words.push_str(level.name());
        }
        words
    }
}

/// The final message in Rex and in Closed when the session has no summary.
pub fn exit_message(code: i32) -> &'static str {
    if code == 0 { "" } else { "Ended with an error" }
}

/// The first successful spawn can follow the wrapper's initial registration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attachment {
    #[serde(flatten)]
    pub request: crate::AttachTaskRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Launched>,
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
    fn only_an_auto_receipt_for_one_host_can_name_a_provider() {
        let mut body = json!({"prompt":"hello","host_id":"studio","route":{"choice":"auto","ultra":false},
            "receipt":{"id":"0123456789abcdef0123456789abcdef","action":"check"}});
        let unpinned: RoutedDispatchRequest = from_value(body.clone()).unwrap();
        assert!(
            serde_json::to_value(unpinned)
                .unwrap()
                .get("provider")
                .is_none()
        );
        for provider in ["codex", "claude", "antigravity"] {
            body["provider"] = json!(provider);
            let parsed: RoutedDispatchRequest = from_value(body.clone()).unwrap();
            assert_eq!(serde_json::to_value(parsed).unwrap()["provider"], provider);
        }
        for (key, value) in [
            ("provider", Value::Null),
            ("provider", json!("agy")),
            ("provider", json!("")),
            ("route", json!({"choice":"auto","ultra":true})),
            ("route", json!({"choice":"opus","ultra":false})),
            ("host_id", Value::Null),
            ("host_id", json!(" ")),
            ("receipt", Value::Null),
        ] {
            let mut invalid = body.clone();
            invalid[key] = value;
            assert!(
                from_value::<RoutedDispatchRequest>(invalid).is_err(),
                "{key}"
            );
        }
        for key in ["host_id", "receipt", "route"] {
            let mut invalid = body.clone();
            invalid.as_object_mut().unwrap().remove(key);
            assert!(
                from_value::<RoutedDispatchRequest>(invalid).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn a_launch_rejects_positional_fields_and_object_spellings_of_names() {
        let id = "0123456789abcdef0123456789abcdef";
        let body = json!({"prompt":"hello","host_id":"studio","provider":"codex",
            "route":{"choice":"auto","ultra":false},"receipt":{"id":id,"action":"start"}});
        let rejected = |invalid: Value| {
            let raw = serde_json::to_vec(&invalid).unwrap();
            assert!(
                serde_json::from_slice::<RoutedDispatchRequest>(&raw).is_err(),
                "{invalid}"
            );
            assert!(from_value::<RoutedDispatchRequest>(invalid).is_err());
        };
        for (field, value) in [
            ("provider", json!({"codex":null})),
            ("receipt", json!([id, "start"])),
            ("receipt", json!({"id":id,"action":{"start":null}})),
            ("route", json!(["auto", false])),
            ("route", json!({"choice":{"auto":null},"ultra":false})),
        ] {
            let mut invalid = body.clone();
            invalid[field] = value;
            rejected(invalid);
        }
        rejected(json!([
            "hello",
            null,
            null,
            "studio",
            body["route"],
            body["receipt"],
            "codex"
        ]));
        let raw = body.to_string();
        for (key, extra) in [
            ("provider", "claude"),
            ("action", "check"),
            ("choice", "astra"),
        ] {
            let field = format!(r#""{key}":"#);
            let duplicate = raw.replacen(&field, &format!(r#"{field}"{extra}",{field}"#), 1);
            assert_ne!(duplicate, raw);
            assert!(serde_json::from_str::<RoutedDispatchRequest>(&duplicate).is_err());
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
