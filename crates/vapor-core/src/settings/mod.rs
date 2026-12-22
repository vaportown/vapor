// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Stubs for the removed scoped settings. No definition is ever written, so none of
//! this reads anything. It goes when its callers do.

use crate::mission_routing::MissionRoutingPreferences;
use serde_json::Value;

pub const CLASS_ORDERS_KEY: &str = "/route/class_orders";
pub const PLACEMENT_KEYS: [&str; 4] = [
    "/placement/buckets",
    "/placement/default_provider",
    "/placement/max_panes_per_window",
    "/placement/rules",
];
pub const DEFINITION_FORMAT: &str = "definition/1";
pub const MAX_DEFINITION_BYTES: usize = 64 * 1024;

pub struct Problem {
    pub path: String,
}

#[derive(Default)]
pub struct Resolved {
    pub problems: Vec<Problem>,
}

impl Resolved {
    pub fn value(&self, _pointer: &str) -> Option<&Value> {
        None
    }
}

pub fn resolve_global(_document: &Value) -> Resolved {
    Resolved::default()
}

pub fn class_orders(_resolved: &Resolved) -> Result<MissionRoutingPreferences, String> {
    Err("scoped settings were removed".into())
}
