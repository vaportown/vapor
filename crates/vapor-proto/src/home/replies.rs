// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Only a person opening Replies can request transcript text.

use serde::{Deserialize, Serialize};

/// An opaque reference to one revision of one exchange in this session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Key {
    pub session: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    List { after: Option<String> },
    Open { key: Key },
    Mark { key: Key, revision: u64, read: bool },
}

/// A list row carries excerpts. Open returns the verified exchange.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub key: Key,
    pub at: super::Secs,
    pub project: String,
    pub title: String,
    pub prompt: String,
    pub answer: String,
    pub read: bool,
    pub revision: u64,
}

impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reply")
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub rows: Vec<Item>,
    pub next: Option<String>,
    pub partial: bool,
}
