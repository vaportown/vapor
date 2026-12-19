// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Attention: the bodies of `/v2/attention`. One program at a time holds the
//! person's attention at a host; the rest wait in line. The daemon grants the head
//! of the line when presence allows and says how the holder may show itself.

use serde::{Deserialize, Serialize};

use crate::Timestamp;
use crate::presence::State as Presence;

/// How long a hold lasts unless the request asks otherwise.
pub const DEFAULT_HOLD_SECS: u64 = 120;
/// The longest hold one request may ask for.
pub const MAX_HOLD_SECS: u64 = 600;
/// The longest one request may wait for its turn, in seconds.
pub const MAX_WAIT_SECS: u64 = 60;
/// A waiting request whose program has not asked about it for this long past its
/// last wait ends.
pub const ABANDONED_AFTER_MS: u64 = 15_000;
/// How long the head of the line waits for a typing pause before it is granted
/// without focus.
pub const TYPING_LIMIT_MS: u64 = 8_000;

/// Why a program wants the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// A window the person should look at, such as a sign-in.
    Window,
    /// A question the person answers.
    Question,
    /// An approval of an action.
    Approval,
}

impl Purpose {
    pub const ALL: [Purpose; 3] = [Purpose::Window, Purpose::Question, Purpose::Approval];

    pub const fn as_str(self) -> &'static str {
        match self {
            Purpose::Window => "window",
            Purpose::Question => "question",
            Purpose::Approval => "approval",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == value)
    }
}

/// How the holder may show itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presentation {
    /// Bring the window forward and take keyboard focus.
    Front,
    /// Show above other windows without taking keyboard focus.
    NoFocus,
    /// Open behind the active window, with no focus and no sound.
    Behind,
}

impl Presentation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Presentation::Front => "front",
            Presentation::NoFocus => "no_focus",
            Presentation::Behind => "behind",
        }
    }
}

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Waiting,
    Held,
    Ended,
}

/// Why a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// The holder, or the program that asked, released it.
    Released,
    /// The hold's time ran out.
    Expired,
    /// The process or session that held it exited.
    HolderExited,
    /// The program that asked stopped asking while it waited.
    Abandoned,
}

/// The body of `POST /v2/attention`. With `id`, it asks about a request already
/// made: a waiting request keeps its place, and a held one is extended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<Purpose>,
    /// Goes ahead of requests that are not urgent and ignores presence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    /// Ignores presence, but keeps its place in line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub now: bool,
    /// How long the hold lasts once granted, 1 to [`MAX_HOLD_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_secs: Option<u64>,
    /// How long this request waits for the turn before it answers, 0 to
    /// [`MAX_WAIT_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_secs: Option<u64>,
    /// The process that holds the attention; the hold ends when it exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// With the person's token, the session this request is for, as a notification
    /// names it. A session token always speaks for its own session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The daemon's answer about one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub purpose: Purpose,
    pub state: Standing,
    /// How to show, once held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Presentation>,
    /// Requests ahead of this one while it waits, counting the holder.
    #[serde(default)]
    pub ahead: u32,
    /// The presence state when the daemon answered.
    pub presence: Presence,
    /// When the hold ends unless it is extended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Why it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ending>,
}

/// One request as `GET /v2/attention` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub id: String,
    pub purpose: Purpose,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    /// The session that asked, when a session's token asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// When it was granted, or when it arrived while it waits.
    pub since: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Presentation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
}

/// The body of `GET /v2/attention`: the holder and the line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub presence: Presence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<Listed>,
    #[serde(default)]
    pub waiting: Vec<Listed>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_serde() {
        for purpose in Purpose::ALL {
            assert_eq!(Purpose::parse(purpose.as_str()), Some(purpose));
            assert_eq!(
                serde_json::to_value(purpose).unwrap(),
                serde_json::json!(purpose.as_str())
            );
        }
        for p in [
            Presentation::Front,
            Presentation::NoFocus,
            Presentation::Behind,
        ] {
            assert_eq!(
                serde_json::to_value(p).unwrap(),
                serde_json::json!(p.as_str())
            );
        }
    }

    #[test]
    fn an_ask_refuses_unknown_fields_and_writes_only_what_is_set() {
        assert!(serde_json::from_str::<Ask>(r#"{"purpose":"window","app":"x"}"#).is_err());
        let ask = Ask {
            purpose: Some(Purpose::Question),
            ..Ask::default()
        };
        assert_eq!(
            serde_json::to_value(&ask).unwrap(),
            serde_json::json!({"purpose":"question"})
        );
    }
}
