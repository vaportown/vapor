// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Person-selected context. No permission decision reads these records.

use crate::{ProviderKind, field::valid_topic, valid_display_text};
use serde::{Deserialize, Serialize};

pub const ROUTE: &str = "/v1/guidance";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Only used outside sessions. In a session the host supplies the project and client.
    pub folder: String,
    pub edit: Option<Entry>,
    /// The person can preview the effective topics for one local login.
    // Send null as well. Earlier daemons must reject a lookup rather than
    // return topics without checking whether the login is separate.
    #[serde(default)]
    pub preview: Option<crate::AccountId>,
}

// [field.project] A daemon that predates login filtering rejects unknown fields.
#[test]
fn an_ordinary_read_requires_login_filtering_even_without_a_preview() {
    let old = serde_json::json!({"folder": "here", "edit": null});
    let read: Request = serde_json::from_value(old).unwrap();
    let wire = serde_json::to_value(read).unwrap();
    assert_eq!(wire.get("preview"), Some(&serde_json::Value::Null));
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub global: bool,
    pub topic: String,
    /// The revision to replace on input, the stored revision on output.
    pub revision: u64,
    pub instruction: Instruction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Instruction {
    Share {
        clients: Vec<ProviderKind>,
        text: String,
    },
    Revoke,
}

impl Entry {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_topic(&self.topic) {
            return Err("Use a short lowercase topic like release.tests.");
        }
        if self.revision >= i64::MAX as u64 {
            return Err("Use the revision from vapor guidance.");
        }
        match &self.instruction {
            Instruction::Share { clients, text } => {
                if !valid_display_text(text, 1024) || text.trim() != text {
                    return Err("Use one line up to 1024 bytes without outer spaces.");
                }
                if clients.is_empty()
                    || clients.len() > ProviderKind::ALL.len()
                    || clients
                        .iter()
                        .enumerate()
                        .any(|(i, c)| clients[..i].contains(c))
                {
                    return Err("Choose each client once.");
                }
            }
            Instruction::Revoke if self.revision == 0 => {
                return Err("Use the revision from vapor guidance.");
            }
            Instruction::Revoke => {}
        }
        Ok(())
    }
}
