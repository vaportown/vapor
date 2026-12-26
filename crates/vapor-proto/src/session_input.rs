// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person's next turn in a running conversation. Never an agent message or a terminal command.

use crate::{
    selection_effects::{MAX_TYPED, SelectionBinding, SettleSelection, identity_text},
    session_approval::Subject,
};
use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "local-session-input-v1";
pub const STEER_FEATURE: &str = "local-session-steering-v1";
pub const INBOX_REF: &str = "person/";

pub fn valid_text(text: &str) -> bool {
    identity_text(text, MAX_TYPED)
        && text.trim() == text
        && !text.starts_with(['/', '!', '#'])
        && !text.starts_with("Vapor:")
        && !text.contains('@')
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveInput {
    /// The wrapper issues these in order and holds the next poll until
    /// any delivered input has finished or been refused by the terminal.
    pub poll: u64,
    pub prompt_revision: u64,
    pub session_id: String,
    pub instance: String,
    pub binding: SelectionBinding,
    pub idle: bool,
    /// Only for an explicit correction to this exact working turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_turn: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimedInput {
    pub request_id: String,
    pub instance: String,
    pub binding: SelectionBinding,
    pub text: String,
    /// Only for an explicit correction to this exact working turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_turn: Option<String>,
}

pub type SettleInput = SettleSelection;

impl std::fmt::Debug for SendInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendInput")
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub subject: Subject,
    pub instance: String,
    pub generation: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Availability {
    pub prompt_revision: u64,
    pub target: Target,
    pub idle: bool,
    /// Only for an explicit correction to this exact working turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_turn: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timing {
    Reply,
    Queue,
    Steer,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    pub prompt_revision: u64,
    pub target: Target,
    pub request_id: String,
    pub timing: Timing,
    pub text: String,
    /// Only for an explicit correction to this exact working turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_turn: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputKey {
    pub subject: Subject,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    OutcomeUnknown,
    Submitted,
    Refused,
    Cancelled,
    Expired,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub request_id: String,
    pub phase: Phase,
}
