// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's notification records, without I/O: what a record says and the checks it
//! passes, its lifecycle as one state machine, the answer rules, and the reminder
//! schedule. `vapor-store` keeps the rows and `vapord` serves them under
//! `/v2/notifications`.
//!
//! A notification is one record with a key, a kind, and a lifecycle. While a record
//! is unresolved, its key names no other unresolved record, so a need reported
//! again updates the record it opened.

pub mod form;
pub mod machine;
pub mod menu;
pub mod record;

pub use machine::{Command, Effect, Lifecycle, Refusal, Resolution};
pub use record::{
    Answer, AnswerKind, AnswerPath, BrowserTab, Content, Given, How, Kind, Need, Origin, Purpose,
    QuoteRef, Reason, Refs, Request, RequestAction, State, Urgency,
};

/// The feature a daemon that serves notification records lists at `GET /v2/meta`.
pub const NOTIFICATIONS_FEATURE: &str = "notifications";
/// A local person can submit a mailbox answer bound to the displayed host and version.
pub const LOCAL_ANSWER_FEATURE: &str = "local-notification-answer-v1";

/// The key of the record a session's reported need opens: one per session and need,
/// so the need reported again updates it.
pub fn pause_key(session: &str, need: Need) -> String {
    format!("session/{session}/pause/{}", need.as_str())
}

/// The fixed title of a record Vapor opens from what a session reported. The
/// session's own words go in the body.
pub fn detected_title(need: Need) -> &'static str {
    match need {
        Need::Permission => "A session asks for permission",
        Need::Question => "A session asks a question",
        Need::Auth => "A session needs you to sign in",
        Need::Limit => "A session is out of usage",
        Need::Error => "A session stopped on an error",
        Need::Handoff => "A session needs you in the browser",
        Need::Review => "A session asks for a review",
        Need::Pending => "A session left work for you",
        Need::Followup => "A session left a note",
    }
}

/// Where an answer came from: Vapor's own screen.
pub const TERMINAL: &str = "terminal";

/// The name every built-in trigger starts with. A person's trigger cannot take it.
pub const BUILT_IN_PREFIX: &str = "core.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_need_has_a_title_and_a_key() {
        for need in Need::ALL {
            assert!(!detected_title(*need).is_empty());
            let key = pause_key("7c1e", *need);
            record::check_key(&key).unwrap();
            assert!(key.ends_with(need.as_str()));
        }
    }
}
