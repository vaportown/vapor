// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local host's reviewed Sessions projection. Transport credentials stay in headers.
pub mod paired;

use crate::TaskState;
use serde::{Deserialize, Serialize};

pub const READ_FEATURE: &str = "sessions-list-read-v1";
pub const SUBSCRIPTIONS_FEATURE: &str = "view-subscriptions-v1";
pub const PAIRED_ISSUER: &str = "https://vapor.town";
pub const PAIRED_AUDIENCE: &str = "vapor.sessions.paired.v1";
pub const PAIRED_READ_FEATURE: &str = "sessions-list-paired-read-v1";
pub const PAIRED_SUBSCRIPTIONS_FEATURE: &str = "sessions-list-paired-subscriptions-v1";
pub const PAGE_SIZE: usize = 50;
pub const MAX_MEMBERS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionViewQuery {
    #[serde(rename = "sessions.list")]
    SessionsList,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewRequest {
    pub query: SessionViewQuery,
    pub host_id: String,
    pub grant_id: String,
    #[serde(default)]
    pub offset: u16,
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locate: Option<SessionViewTarget>,
}

/// Find only the exact previously authorized row revision inside this same grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewTarget {
    pub id: String,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionViewMode {
    Live,
    Saved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewRow {
    pub id: String,
    pub revision: String,
    pub name: String,
    pub project: Option<String>,
    pub status: TaskState,
    pub mode: SessionViewMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionViewResult {
    Snapshot {
        cursor: String,
        previous: Option<String>,
        offset: u16,
        total: u16,
        rows: Vec<SessionViewRow>,
        reset: bool,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionViewCommand {
    Subscribe {
        subscription: String,
        request: SessionViewRequest,
    },
    Unsubscribe {
        subscription: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewFrame {
    pub subscription: String,
    pub result: SessionViewResult,
}

/// A paired device opens this reference through its separately verified relay identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewLocator {
    pub version: u8,
    pub issuer: String,
    pub audience: String,
    pub host_id: String,
    pub grant_id: String,
}

// The read-only credential is returned once to the local person.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewProfile {
    pub version: u8,
    pub host_id: String,
    pub grant_id: String,
    pub credential: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSessionView {
    pub host_id: String,
    pub project: String,
    pub instance_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareSessionView {
    pub host_id: String,
    pub grant_id: String,
    pub task_id: String,
    pub mode: SessionViewMode,
    pub name: Option<String>,
    pub project_label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedSessionView {
    pub receipt: String,
    pub row: SessionViewRow,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmitSessionView {
    pub host_id: String,
    pub grant_id: String,
    pub receipt: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetSessionViewRow {
    pub host_id: String,
    pub grant_id: String,
    pub row_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeSessionView {
    pub host_id: String,
    pub grant_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionViewApplied {
    pub applied: bool,
}

/// The published view document's stable identifier grammar.
pub fn identifier(value: &str) -> bool {
    value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn opaque_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

impl SessionViewRequest {
    pub fn valid(&self) -> bool {
        !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
            && opaque_id(&self.grant_id, "g-")
            && usize::from(self.offset) < MAX_MEMBERS
            && self.locate.as_ref().is_none_or(|target| {
                self.offset == 0
                    && self.cursor.is_none()
                    && opaque_id(&target.id, "r-")
                    && opaque_id(&target.revision, "v-")
            })
            && (self.offset == 0 || self.cursor.is_some())
            && self.cursor.as_ref().is_none_or(|s| opaque_id(s, "c-"))
    }
}

/// A person-authored display alias, separate from the source title and project path.
pub fn display_label(text: &str) -> bool {
    !text.trim().is_empty() && text.encode_utf16().take(97).count()<=96 &&
        !text.chars().any(|c| c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{206f}'))
}

pub fn reader_credential(text: &str) -> bool {
    text.strip_prefix("vapor-view-").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
