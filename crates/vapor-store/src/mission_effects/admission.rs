// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub(super) fn request_digest(command: &str, args: &serde_json::Value) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut canonical = serde_json::json!([command, args]);
    canonical.sort_all_objects();
    let encoded = serde_json::to_vec(&canonical).map_err(|err| err.to_string())?;
    Ok(format!("sha256:{:x}", Sha256::digest(encoded)))
}
