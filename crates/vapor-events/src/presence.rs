// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The presence reading: the body of `GET /v2/presence` and the data of a
//! `machine.presence.changed` event. It holds a coarse state and its times, never
//! the app, window, or process behind it.

use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// The event type the daemon records when the state settles on a new value.
pub const CHANGED: &str = "machine.presence.changed";

/// Whether the person at the host is free to be interrupted, most busy first.
// spec[impl person.presence.coarse]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The host cannot read the person's session.
    Unknown,
    /// The screen is locked, another login has the console, or no display is on.
    Away,
    /// Another process uses a microphone or camera.
    OnCall,
    /// Screen Sharing or Remote Management serves the host.
    Sharing,
    /// A process holds the display on the way a video player does.
    Watching,
    /// A key was pressed within [`TYPING_WINDOW_MS`].
    Typing,
    /// No keyboard, mouse, or trackpad input for [`IDLE_AFTER_MS`].
    Idle,
    /// None of the above.
    Available,
}

/// A key press this recent counts as typing: the pause the person's interruptions
/// wait for.
pub const TYPING_WINDOW_MS: u64 = 1_500;
/// No input for this long counts as idle.
pub const IDLE_AFTER_MS: u64 = 5 * 60 * 1_000;

impl State {
    pub const ALL: [State; 8] = [
        State::Unknown,
        State::Away,
        State::OnCall,
        State::Sharing,
        State::Watching,
        State::Typing,
        State::Idle,
        State::Available,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            State::Unknown => "unknown",
            State::Away => "away",
            State::OnCall => "on_call",
            State::Sharing => "sharing",
            State::Watching => "watching",
            State::Typing => "typing",
            State::Idle => "idle",
            State::Available => "available",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    /// Reads a comma-separated list such as `available,idle`, without repeats.
    pub fn parse_set(value: &str) -> Result<Vec<Self>, String> {
        let mut states = Vec::new();
        for name in value.split(',') {
            let state = Self::parse(name.trim()).ok_or_else(|| {
                let names: Vec<_> = Self::ALL.iter().map(|s| s.as_str()).collect();
                format!("{name:?} is not a presence state: use {}", names.join(", "))
            })?;
            if !states.contains(&state) {
                states.push(state);
            }
        }
        Ok(states)
    }
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A signal the host could not read on the last sample. Each one the state depends
/// on is counted as present, so an unread microphone reads as a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Session,
    Input,
    Displays,
    Microphone,
    Camera,
    ScreenSharing,
    Video,
}

/// One presence reading.
// spec[impl person.presence.fields]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub state: State,
    /// When the state began, as far as this daemon has seen.
    pub since: Timestamp,
    /// When the host was last sampled.
    pub sampled_at: Timestamp,
    /// The signals the last sample could not read.
    #[serde(default)]
    pub unread: Vec<Signal>,
}

/// The data of a `machine.presence.changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changed {
    pub state: State,
    pub since: Timestamp,
    /// The state recorded before, absent for the first event after the daemon starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<State>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_match_serde() {
        for state in State::ALL {
            assert_eq!(State::parse(state.as_str()), Some(state));
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(state.as_str())
            );
        }
        assert_eq!(State::parse("on-call"), None);
    }

    #[test]
    fn sets_parse_without_repeats_and_refuse_unknown_names() {
        assert_eq!(
            State::parse_set("available, idle,available").unwrap(),
            vec![State::Available, State::Idle]
        );
        let err = State::parse_set("available,busy").unwrap_err();
        assert!(err.contains("\"busy\""), "{err}");
        assert!(State::parse_set("").is_err());
    }

    #[test]
    fn a_reading_carries_only_its_state_times_and_unread_signals() {
        let reading = Reading {
            state: State::OnCall,
            since: Timestamp::from_millis(1_000),
            sampled_at: Timestamp::from_millis(2_000),
            unread: vec![Signal::Microphone],
        };
        let value = serde_json::to_value(&reading).unwrap();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["sampled_at", "since", "state", "unread"]);
        assert_eq!(value["unread"], serde_json::json!(["microphone"]));
        assert_eq!(serde_json::from_value::<Reading>(value).unwrap(), reading);
    }

    #[test]
    fn the_change_event_type_is_registered() {
        assert!(crate::class_of(CHANGED).is_some());
    }
}
