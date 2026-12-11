// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Select the history of a local Vapor record using the identity its caller observed.

use serde::{Deserialize, Serialize};

/// This local daemon serves verified session chapters through its person transport.
pub const FEATURE: &str = "history-chapters-v1";
pub const COMPLETION_FEATURE: &str = "history-turn-completion-v1";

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
        fn id(value: &str) -> bool {
            !value.is_empty()
                && value.len() <= 256
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._:@".contains(&c))
        }
        id(&self.host_id)
            && id(&self.task_id)
            && self.session_id.as_deref().is_none_or(id)
            && (!self.completion_only || (self.session_id.is_some() && self.expand.is_none()))
            && self.expand.is_none_or(|n| (1..=8192).contains(&n))
    }
}
