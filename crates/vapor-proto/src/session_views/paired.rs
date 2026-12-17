// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{PAIRED_AUDIENCE, PAIRED_ISSUER};
use serde::{Deserialize, Serialize};

/// The signed-in device records selected by the issuer and authenticated host connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedSessionAudience {
    pub issuer: String,
    pub audience: String,
    pub account_id: String,
    pub host_id: String,
    pub host_device_id: String,
    pub device_id: String,
}

pub fn device_identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub const BROWSER_VIEW_FEATURE: &str = "browser-view-stills-v1";
pub const BROWSER_VIEW_AUDIENCE: &str = "vapor.browser.view.v1";

impl PairedSessionAudience {
    pub fn valid(&self) -> bool {
        self.audience == PAIRED_AUDIENCE && self.current_pair()
    }

    pub fn valid_for_input(&self) -> bool {
        self.audience == crate::session_input::paired::AUDIENCE && self.current_pair()
    }

    pub fn valid_for_fuel(&self) -> bool {
        self.audience == crate::fuel_views::PAIRED_FUEL_AUDIENCE && self.current_pair()
    }

    pub fn valid_for_browser(&self) -> bool {
        self.audience == BROWSER_VIEW_AUDIENCE && self.current_pair()
    }

    fn current_pair(&self) -> bool {
        self.issuer == PAIRED_ISSUER
            && self.device_id != self.host_device_id
            && [
                self.account_id.as_str(),
                self.device_id.as_str(),
                self.host_device_id.as_str(),
            ]
            .into_iter()
            .all(device_identifier)
            && !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
    }
}

/// The local person chooses the destination and reviews records separately.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePairedSessionView {
    pub host_id: String,
    pub project: String,
    pub instance_id: String,
    pub device_id: String,
}
