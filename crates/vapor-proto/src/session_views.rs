// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The rows of the old screen's Sessions table.
use crate::TaskState;
use serde::{Deserialize, Serialize};

pub const PAGE_SIZE: usize = 50;
pub const MAX_MEMBERS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionViewQuery {
    #[serde(rename = "sessions.list")]
    SessionsList,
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

/// The published view document's stable identifier grammar.
pub fn identifier(value: &str) -> bool {
    value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A person-authored display alias, separate from the source title and project path.
pub fn display_label(text: &str) -> bool {
    !text.trim().is_empty() && text.encode_utf16().take(97).count()<=96 &&
        !text.chars().any(|c| c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{206f}'))
}

