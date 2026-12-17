// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Person-only controls on the local host with Mission execution enabled.
//! These use actor IDs, separate from v1 ledgers and the portable command vocabulary.

use crate::session_approval::Subject;
use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "local-session-keep-v1";
pub const PAGE_SIZE: usize = 32;
pub const MAX_PROMPT_BYTES: usize = 8192;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keep {
    pub request_id: String,
    pub subject: Subject,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kept {
    pub mission: String,
    pub request_id: String,
    pub subject: Subject,
    pub kept: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptPage {
    pub host_id: String,
    pub missions: Vec<KeptMission>,
    /// Pass this ID as the next exclusive cursor.
    pub next: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptMission {
    pub id: String,
    pub title: String,
    pub project: Option<String>,
    pub status: String,
    pub revision: u64,
    pub can_prompt: bool,
    /// Only when one active child has an unambiguous current session.
    pub subject: Option<Subject>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub request_id: String,
    pub host_id: String,
    pub expected_revision: u64,
    pub prompt: String,
}

/// Admission only. The command receipt carries the subsequent launch result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queued {
    pub mission: String,
    pub request_id: String,
    pub entry: String,
    pub state: String,
}
