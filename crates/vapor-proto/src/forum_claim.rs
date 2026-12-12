// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Commands for a timed claim held on the host named in the work item's ID.
use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "local-forum-claim-deadlines-v1";

/// Read a host's current fence without relying on the bounded Forum index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimLookup {
    pub project: String,
    pub work_item_id: String,
}

/// A point-in-time view supplies no proof of a committed operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimView {
    pub work_item_id: String,
    pub fence: i64,
    pub holder: Option<String>,
    pub status: String,
    pub expires_at_secs: Option<u64>,
    pub as_of_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimCommand {
    pub request_id: String,
    pub project: String,
    pub work_item_id: String,
    pub expected_fence: i64,
    pub operation: ClaimOperation,
}

/// The host supplies both the holder from the credential and the current time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClaimOperation {
    Claim {
        title: String,
        #[serde(default)]
        advisory_paths: Vec<String>,
        #[serde(default)]
        depends_on: Vec<String>,
        lease_secs: u32,
    },
    Renew {
        lease_secs: u32,
    },
    TakeOver {
        lease_secs: u32,
    },
    Release {},
    Expire {},
    Complete {},
}

/// A receipt describes the committed operation. A client reads the current task
/// again before using a recovered receipt to continue work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimReceipt {
    pub event_seq: u64,
    pub work_item_id: String,
    pub fence: i64,
    pub holder: Option<String>,
    pub status: String,
    pub expires_at_secs: Option<u64>,
    pub committed_at_secs: u64,
    pub overlapping_tasks: Vec<String>,
    pub more_overlapping_tasks: bool,
}

/// Existing free-form task IDs stay in the legacy scheme. Timed claims reserve
/// only this complete shape, including the 16-hex authoritative device ID.
pub fn authority(work_item_id: &str) -> Option<&str> {
    let (device, key) = work_item_id.strip_prefix("claim.")?.split_once('.')?;
    (device.len() == 16
        && device
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && valid_key(key))
    .then_some(device)
}

pub fn valid_key(key: &str) -> bool {
    (1..=96).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::ClaimOperation;
    use serde_json::json;

    #[test]
    fn a_terminal_claim_operation_has_only_its_kind() {
        for kind in ["release", "expire", "complete"] {
            let shape = json!({"kind":kind});
            let op = serde_json::from_value::<ClaimOperation>(shape.clone()).unwrap();
            assert_eq!(serde_json::to_value(op).unwrap(), shape);
            for extra in ["lease_secs", "title", "unrecognized"] {
                let mut edited = shape.clone();
                edited[extra] = json!(20);
                assert!(
                    serde_json::from_value::<ClaimOperation>(edited).is_err(),
                    "{kind} {extra}"
                );
            }
        }
    }
}
