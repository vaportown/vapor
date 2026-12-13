// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Select the history of a local Vapor record using the identity its caller observed.

use serde::{Deserialize, Serialize};

/// This local daemon serves verified session chapters through its person transport.
pub const FEATURE: &str = "history-chapters-v1";
pub const COMPLETION_FEATURE: &str = "history-turn-completion-v1";
pub const SUMMARIES_FEATURE: &str = "history-session-summaries-v1";
pub const MAX_SESSION_SUMMARIES: usize = 32;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionSelection {
    pub task_id: String,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaryQuery {
    pub host_id: String,
    pub tasks: Vec<SessionSelection>,
}

impl SessionSummaryQuery {
    pub fn valid(&self) -> bool {
        (1..=MAX_SESSION_SUMMARIES).contains(&self.tasks.len())
            && id(&self.host_id)
            && self.tasks.iter().enumerate().all(|(i, row)| {
                id(&row.task_id)
                    && row.session_id.as_deref().is_none_or(id)
                    && !self.tasks[..i]
                        .iter()
                        .any(|other| other.task_id == row.task_id)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSummary {
    pub turn: u32,
    pub exchange_id: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingTurn {
    pub turn: u32,
    pub exchange_id: String,
    pub request: String,
    pub response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterSummary {
    pub first_turn: u32,
    pub last_turn: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub summary: String,
}

/// Private local view. Never attach this text to stored or synchronized tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    pub task_id: String,
    pub session_id: Option<String>,
    pub source: String,
    pub chapter: ChapterSummary,
    pub latest_turn: TurnSummary,
    pub pending_from: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_turn: Option<PendingTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaries {
    pub host_id: String,
    pub sessions: Vec<SessionSummary>,
}

impl SessionSummaryQuery {
    /// A short batch means some rows were unavailable. Reject unrequested rows,
    /// duplicates, and summaries that no longer match the selected wrapper.
    pub fn accepts(&self, result: &SessionSummaries) -> bool {
        self.valid()
            && self.host_id == result.host_id
            && result.sessions.len() <= self.tasks.len()
            && result.sessions.iter().enumerate().all(|(n, row)| {
                self.tasks
                    .iter()
                    .any(|asked| asked.task_id == row.task_id && asked.session_id == row.session_id)
                    && !result.sessions[..n]
                        .iter()
                        .any(|other| other.task_id == row.task_id)
                    && matches!(row.source.as_str(), "supplied_digests" | "indexed_activity")
                    && row.chapter.first_turn > 0
                    && row.chapter.first_turn <= row.chapter.last_turn
                    && row.chapter.last_turn == row.latest_turn.turn
                    && row
                        .chapter
                        .title
                        .as_ref()
                        .is_none_or(|value| !value.trim().is_empty() && value.chars().count() <= 96)
                    && !row.chapter.summary.trim().is_empty()
                    && !row.latest_turn.summary.trim().is_empty()
                    && !row.latest_turn.exchange_id.is_empty()
                    && row.pending_turn.as_ref().is_none_or(|turn| {
                        row.pending_from == Some(turn.turn)
                            && turn.turn > 0
                            && !turn.exchange_id.is_empty()
                            && turn.request.chars().count() <= 2048
                            && turn.response.chars().count() <= 2048
                    })
            })
    }
}

fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._:@".contains(&c))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterQuery {
    pub host_id: String,
    pub task_id: String,
    pub session_id: Option<String>,
    pub expand: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub completion_only: bool,
}

impl ChapterQuery {
    pub fn valid(&self) -> bool {
        id(&self.host_id)
            && id(&self.task_id)
            && self.session_id.as_deref().is_none_or(id)
            && (!self.completion_only || (self.session_id.is_some() && self.expand.is_none()))
            && self.expand.is_none_or(|n| (1..=8192).contains(&n))
    }
}
