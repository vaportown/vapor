// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What one session asks, for the wrapper that shows it below the client.
//!
//! Only the wrapper of that session may use these routes, and only for what its session asks.
//! The rest of the queue is on the person's own screen ([`crate::home`]).
//!
//! The questions and their answers have the types of that screen. A running wrapper can be older
//! or newer than the daemon. When their [`FORMAT`](crate::home::FORMAT) differs, the daemon
//! answers 426, and the question stays on the screen alone until the wrapper is replaced. An
//! earlier daemon answers 404.

use crate::home::{HomeRequest, Need};
use serde::{Deserialize, Serialize};

/// Takes a [`Read`] and answers with [`Asks`].
pub const READ: &str = "/v2/question/below";
/// Takes an [`Act`] and answers with a [`HomeReply`](crate::home::HomeReply).
pub const ACT: &str = "/v2/question/below/act";
/// The daemon holds a [`Read`] for at most this long.
pub const HOLD_SECS: u64 = 20;

/// The first line of each question in a form of several. A client shows them together. Vapor asks
/// one after the other, and at last whether all the answers may go.
#[must_use]
pub fn part_of_form(nth: usize, count: usize) -> String {
    format!("Question {nth} of {count}")
}

/// Whether another question follows the answer to this one at once.
#[must_use]
pub fn is_part_of_form(need: &Need) -> bool {
    let first = need.text.lines().next().unwrap_or_default();
    let numbers = first
        .strip_prefix("Question ")
        .and_then(|rest| rest.split_once(" of "));
    let is_number = |text: &str| text.parse::<usize>().is_ok();
    need.seen.starts_with("question-")
        && numbers.is_some_and(|(nth, count)| is_number(nth) && is_number(count))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Read {
    pub format: u32,
    pub session_id: String,
    /// The wrapper's own mark, as in its other requests.
    pub instance: String,
    /// The version that the wrapper has. The daemon answers when there is another one. Without a
    /// version it answers at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub have: Option<u64>,
    /// The questions that stand below the client while this request is held. Vapor calls nobody
    /// to its own screen for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shows: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Asks {
    /// Of `needs` alone. The same needs have the same version, also after a restart.
    pub version: u64,
    /// In the order of the queue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// Somebody has just come to the session from this question, so what they type goes to it.
    /// The daemon says so once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Act {
    pub format: u32,
    pub session_id: String,
    pub instance: String,
    /// [`HomeRequest::Answer`] or [`HomeRequest::Later`], for a question of this session. The
    /// daemon refuses everything else.
    pub request: HomeRequest,
}
