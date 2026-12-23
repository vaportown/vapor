// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A permission menu on a client's screen, and the person's answer to it.
//!
//! A session's wrapper posts a [`Report`] to [`PATH`] while its client shows a menu that
//! the person can answer elsewhere. The daemon holds the request open until they do. The
//! wrapper checks its screen again, presses the answer, and reports what came of it.
//!
//! A wrapper runs until its session is idle, so the daemon may be from another release.
//! Neither side refuses a field that it doesn't know.

use serde::{Deserialize, Serialize};

/// Use a separate route so wrappers that ignore expiry never get an answer.
pub const PATH: &str = "/v2/permission-menu/timed";
/// The most text that a wrapper offers. A longer request has to be read in the client.
pub const MAX_TEXT: usize = 64 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Menu {
    /// Counts the menus of one wrapper. A menu whose words change is another menu.
    pub id: u64,
    /// All of what the client wants to do.
    pub text: String,
    /// What the client says about it, such as why it asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Why Vapor left it to the person: the fixed rule that matched, or its review's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// It is about money, secrets, or a delete that nothing brings back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub care: bool,
}

// The words are the person's work, secrets included. They belong on their screen only.
impl std::fmt::Debug for Menu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Menu")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub session_id: String,
    /// The wrapper process that counts the menus.
    pub instance: String,
    /// The menu on screen. `None` when there is none that the person can answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<Menu>,
    /// What came of the last answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub took: Option<Took>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
}

/// The person allows menu `id` this once, or rejects it. There is no lasting answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: u64,
    pub allow: bool,
    /// End of the daemon's interval on the host's continuous clock.
    expires_at_ms: u64,
}

impl Answer {
    /// Includes the time the daemon waits for the wrapper to collect the answer.
    pub const LIFETIME_MS: u64 = 5_000;

    pub fn new(id: u64, allow: bool, now_ms: u64) -> Self {
        Self {
            id,
            allow,
            expires_at_ms: now_ms.saturating_add(Self::LIFETIME_MS),
        }
    }

    /// A missing clock or a reading before issue cannot authorize a key.
    pub fn current(self, now_ms: Option<u64>) -> bool {
        now_ms.is_some_and(|now| {
            (1..=Self::LIFETIME_MS).contains(&self.expires_at_ms.saturating_sub(now))
        })
    }
}

/// Whether the wrapper pressed the answer to menu `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Took {
    pub id: u64,
    pub pressed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_valid_only_in_its_original_interval() {
        let answer = Answer::new(3, true, 10_000);
        assert!(answer.current(Some(10_000)));
        assert!(answer.current(Some(14_999)));
        assert!(!answer.current(Some(15_000)));
        assert!(!answer.current(Some(9_999)));
        assert!(!answer.current(None));
        assert!(serde_json::from_str::<Reply>(r#"{"answer":{"id":3,"allow":true}}"#).is_err());
    }

    #[test]
    fn either_side_can_be_from_a_later_release() {
        let report: Report = serde_json::from_str(
            r#"{"session_id": "s", "instance": "i", "later": 1,
                "menu": {"id": 3, "text": "Run cargo test", "later": true}}"#,
        )
        .unwrap();
        let menu = report.menu.unwrap();
        assert_eq!((menu.id, menu.held, menu.care), (3, None, false));
        assert_eq!(report.took, None);
        let reply: Reply =
            serde_json::from_str(r#"{"answer": {"id": 3, "allow": true, "expires_at_ms": 15000, "later": 1}, "later": 1}"#)
                .unwrap();
        assert_eq!(reply.answer, Some(Answer::new(3, true, 10_000)));
        assert_eq!(serde_json::from_str::<Reply>("{}").unwrap().answer, None);
    }

    #[test]
    fn a_printed_menu_keeps_its_words_out_of_logs() {
        let menu = Menu {
            id: 1,
            text: "Run deploy --token abc".into(),
            detail: Some("It needs abc".into()),
            held: Some("It sends abc".into()),
            care: true,
        };
        assert!(!format!("{menu:?}").contains("abc"));
    }
}
