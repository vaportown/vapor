// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::HostId;
use serde::{Deserialize, Serialize};

pub const MODEL_SELECTION_FEATURE: &str = "dispatch-model-selection";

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, from_value, json};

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
