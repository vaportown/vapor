// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Person-selected context. No permission decision reads these records.

use crate::{ProviderKind, field::valid_topic, views::valid_text};
use serde::{Deserialize, Serialize};

pub const ROUTE: &str = "/v1/guidance";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Only used outside sessions. In a session the host supplies the project and client.
    pub folder: String,
    pub edit: Option<Entry>,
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
                if !valid_text(text, 1024) || text.trim() != text {
                    return Err("Use one line up to 1024 bytes without outer spaces.");
                }
                if clients.is_empty()
                    || clients.len() > 3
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
