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

/// The client supplies the text. Only the broker can mark a staged field.
#[must_use]
pub fn native_version(nonce: u128, staged: bool) -> String {
    let prefix = if staged { STAGED } else { "question-" };
    format!("{prefix}{nonce:032x}")
}

// A terminal menu can also scroll, resize, or change an editor. Older
// wrappers used the same button IDs for those steps and for answers.
const ANSWERS: &str = "question-answers-";
const MENU: &str = "question-menu-";

/// Bind the meaning of the buttons to the exact form being displayed.
#[must_use]
pub fn terminal_version(nonce: u128, form: u64, answers: bool) -> String {
    let prefix = if answers { ANSWERS } else { "question-" };
    format!("{prefix}{nonce:032x}-{form}")
}

/// On a partial menu the wrapper knows which buttons submit an answer.
/// Keep the existing pick IDs and bind that boundary to the revision.
#[must_use]
pub fn menu_version(nonce: u128, form: u64, answers: usize) -> String {
    format!("{MENU}{answers}-{nonce:032x}-{form}")
}

/// A scrollable list can have just one visible action. Even then the
/// desktop cannot offer the partial list as the complete set of answers.
#[must_use]
pub fn terminal_menu(need: &Need) -> bool {
    need.seen.starts_with(MENU)
}

/// A real answer may have the same words as a control.
#[must_use]
pub fn is_terminal_control(need: &Need, id: &str) -> bool {
    let Some(pick) = id.strip_prefix("pick-") else {
        return id == "reveal";
    };
    if need.seen.starts_with(ANSWERS) {
        return false;
    }
    // Menus from older wrappers have no known answer buttons.
    let answers = need
        .seen
        .strip_prefix(MENU)
        .and_then(|s| s.split_once('-'))
        .and_then(|(count, _)| count.parse::<usize>().ok())
        .unwrap_or(0);
    !pick.parse().is_ok_and(|n| (1..=answers).contains(&n))
}

/// Whether another question follows the answer to this one at once.
#[must_use]
pub fn is_part_of_form(need: &Need) -> bool {
    if need.client == Some(Client::OpenCode) {
        // A single field can have any title, including "Question 1 of 2".
        return need.seen.starts_with(STAGED);
    }
    let Some((first, body)) = need.text.split_once('\n') else {
        return false;
    };
    // A blank line here begins the option descriptions of a single
    // question whose own text happens to look like a counter.
    if !need.seen.starts_with("question-")
        || body
            .lines()
            .next()
            .is_none_or(|line| line.trim().is_empty())
    {
        return false;
    }
    let Some((nth, count)) = first
        .strip_prefix("Question ")
        .and_then(|s| s.split_once(" of "))
    else {
        return false;
    };
    let (Ok(nth), Ok(count)) = (nth.parse::<usize>(), count.parse::<usize>()) else {
        return false;
    };
    count > 1 && (1..=count).contains(&nth)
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
