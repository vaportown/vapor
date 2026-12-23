// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Cloud sync is gone, so no column refers to a stored object.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct JsonBlob {
    pub sha256: String,
    pub bytes: usize,
    pub mime: String,
}

impl JsonBlob {
    pub fn from_value(_value: &Value) -> Result<Option<Self>, String> {
        Ok(None)
    }
}
