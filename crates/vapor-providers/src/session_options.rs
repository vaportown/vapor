// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Per-session choices travel with the wrapper's registration, even with Rex recovery off.

use crate::rex_recovery::Options;
use serde::{Deserialize, Serialize};

pub const FACET: &str = "vapor.session_options";

/// Older wrappers send just the request. Only the allowlisted settings can cross this boundary.
#[derive(Serialize, Deserialize)]
pub struct WithOptions<T> {
    #[serde(flatten)]
    pub request: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Box<Options>>,
}
