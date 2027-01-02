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

use crate::home::{
    Chapter, Client, FuelHistory, HomeRequest, Live, Mission, Need, Secs, Session, SessionState,
};
use crate::work;
use serde::{Deserialize, Serialize};

/// Takes a [`Read`] and answers with [`Asks`].
pub const READ: &str = "/v2/question/below";
/// Takes a [`PaneRead`] and answers with a [`Pane`]. This request never reports a visible question.
pub const DETAILS: &str = "/v2/session/details";
/// Takes an [`Act`] and answers with a [`HomeReply`](crate::home::HomeReply).
pub const ACT: &str = "/v2/question/below/act";
/// The daemon holds a [`Read`] for at most this long.
pub const HOLD_SECS: u64 = 20;

/// A reader has no actions and makes no claims about visible questions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRead {
    pub format: u32,
    pub session_id: String,
    pub instance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub have: Option<u64>,
    /// Ask for complete records only while the reader is open.
    #[serde(default)]
    pub expanded: bool,
    /// Only while reading a mission log. Zero asks for the latest page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_through: Option<u64>,
}

/// The part of Home that belongs to one open Rex pane. The wrapper cannot
/// choose a different session, mission, or login. No input requests travel here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub version: u64,
    /// Absent when the person has disabled details or the session has closed.
    pub details: Option<Details>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub session: Session,
    /// The open prompt has a saved final answer. This says nothing about
    /// closing its pane, which requires a separate review and receipt.
    #[serde(default)]
    pub answered: bool,
    /// The short label from Usage. The login's address and ID stay on Home.
    pub login_code: String,
    /// Activity on this login, when the daemon can count it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<u32>,
    /// The open session and its current mission, only while expanded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fuel: Vec<FuelHistory>,
    pub limits: Vec<Limit>,
    pub live: Vec<Live>,
    /// Newest first. The expanded reader gets all the chapters.
    pub chapters: Vec<Chapter>,
    pub earlier: usize,
    pub mission: Option<Mission>,
    /// A request in another pane can still need an answer while work is paused.
    /// The prompt and its controls stay with the session that asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mission_needs_you: bool,
    /// Present when the mission log holds complete entries for this page.
    pub log: Option<LogPage>,
    /// Only a worker's own expanded pane gets its full assignment here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<String>,
    pub members: Vec<Member>,
    pub work: Vec<work::Card>,
    pub work_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogPage {
    /// Echo the requested upper bound, so a late page can never replace another.
    pub through: u64,
    pub older: Option<u64>,
    pub newer: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub name: String,
    pub left: u8,
    pub resets: Option<Secs>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<String>,
    pub client: Client,
    pub state: SessionState,
    pub chat: bool,
}

/// The first line of each question in a form of several. A client shows them together. Vapor asks
/// one after the other, and at last whether all the answers may go.
#[must_use]
pub fn part_of_form(nth: usize, count: usize) -> String {
    format!("Question {nth} of {count}")
}

// The OpenCode broker tells us when the next field or review follows.
// Keep that fact with the version on every surface, including older
// screens that recognize only the question prefix.
const STAGED: &str = "question-staged-";
const OPENCODE: &str = "question-opencode-";
const PANE: &str = "question-pane-";
const STAGED_PANE: &str = "question-pane-staged-";

/// [queue.changed] Bind Edit draft to this field while preserving
/// whether the broker will ask for a review after the answer.
#[must_use]
pub fn pane_version(nonce: u128, need: &Need) -> String {
    let prefix = if need.seen.starts_with(STAGED) {
        STAGED_PANE
    } else {
        PANE
    };
    format!("{prefix}{nonce:032x}")
}

#[must_use]
pub fn pane_draft(seen: &str) -> bool {
    seen.starts_with(PANE)
}

/// The client supplies the text. Only the broker can mark a staged field.
#[must_use]
pub fn native_version(nonce: u128, staged: bool) -> String {
    let prefix = if staged { STAGED } else { "question-" };
    format!("{prefix}{nonce:032x}")
}

/// [queue.person-answers] A session can supply a native question, too.
/// Only fields registered by the verified OpenCode wrapper can match
/// a terminal draft. Staged fields keep their review marker.
#[must_use]
pub fn opencode_version(nonce: u128, staged: bool) -> String {
    if staged {
        native_version(nonce, true)
    } else {
        format!("{OPENCODE}{nonce:032x}")
    }
}

#[must_use]
pub fn opencode_field(need: &Need) -> bool {
    need.client == Some(Client::OpenCode)
        && need.kind == crate::home::NeedKind::Question
        && need.id.strip_prefix("native-").is_some_and(|id| {
            id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && need
                    .seen
                    .strip_prefix(STAGED)
                    .or_else(|| need.seen.strip_prefix(OPENCODE))
                    == Some(id)
        })
}

// Terminal forms keep the choice indices separate from the custom answer.
const ANSWERS: &str = "question-answers-";

#[must_use]
pub fn terminal_version(nonce: u128, form: u64, answers: bool) -> String {
    let prefix = if answers { ANSWERS } else { "question-" };
    format!("{prefix}{nonce:032x}-{form}")
}

/// A terminal editor needs a single line. Hooks, OpenCode, and
/// mailbox replies can carry multiple lines.
#[must_use]
pub fn terminal_answers(need: &Need) -> bool {
    need.seen.starts_with(ANSWERS)
}

/// The hook, broker and terminal receive option indices separately
/// from a write-in. A mailbox receives the complete written answer.
#[must_use]
pub fn structured_choices(need: &Need) -> bool {
    need.id.starts_with("native-") || terminal_answers(need)
}

/// Whether another question follows the answer to this one at once.
#[must_use]
pub fn is_part_of_form(need: &Need) -> bool {
    if need.client == Some(Client::OpenCode) {
        return need.seen.starts_with(STAGED) || need.seen.starts_with(STAGED_PANE);
    }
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
    /// Unsent answers, identified without the words or selections.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writing: Vec<Writing>,
    /// Only in the first request after a person chose Edit draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Asks {
    /// Of the fields on this link, stable across daemon restarts.
    pub version: u64,
    /// In the order of the queue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// Somebody has just come to the session from this question, so what they type goes to it.
    /// The daemon says so once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<String>,
    /// A one-time request from the local screen. This cannot send an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<Fetch>,
    /// A live OpenCode field to match against its terminal editor when
    /// questions below the session are off. Never display it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<Box<Need>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writing {
    pub need: String,
    pub seen: String,
    /// Changes when the person edits a draft that Home has read.
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fetch {
    pub writing: Writing,
    pub request: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub request: u64,
    pub text: crate::home::AnswerDraft,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picks: Vec<usize>,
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
