// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the old screen's conversation panel reads from a host's Forum search. It goes
//! with that screen.
use serde::{Deserialize, Serialize};

/// Only addressable posts are returned by the conversation panel search.
/// Reopen using the thread and inclusive post cursor on this same host.
#[derive(Clone, Serialize, Deserialize)]
pub struct ForumMatches {
    pub host_id: String,
    pub project: String,
    pub mode: ForumMode,
    pub partial: bool,
    pub hits: Vec<ForumMatch>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ForumMatch {
    pub id: String,
    pub thread_id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForumMode {
    Lexical,
    Semantic,
}
