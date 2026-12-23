// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the summaries of sessions share between the daemon, its database, and the command.

use serde::{Deserialize, Serialize};

/// A summary route must also advertise the selected level for its release.
pub const SUMMARY_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A session may check its own eligibility without reading settings or text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaryCheck {
    pub gate: SummaryGate,
    pub last_check: SummaryObservation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryGate {
    Off,
    OutsideScope,
    WaitingForFuel,
    Enabled,
}

/// The last observed outcome belongs to one session, conversation, and policy.
/// It says nothing about a newer turn or whether a past result remains available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryObservation {
    #[default]
    Unknown,
    EarlierConversation,
    WaitingForCapacity,
    WaitingForFuel,
    WaitingForModel,
    Summarized,
    TurnOnly,
    LocalStatus,
    ReplyFallback,
    Cached,
    Unavailable,
}

/// These local status entries preserve the timeline without exposing partial replies.
pub const OVERSIZED_TURN: &str = "Summary unavailable. Turn exceeds the size limit.";
pub const FAILED_TURN: &str = "Summary unavailable. Turn failed.";
pub const INTERRUPTED_TURN: &str = "Summary unavailable. Turn interrupted.";

/// A local status preserves the turn's place but has no selectable content.
pub fn has_original(text: &str) -> bool {
    !matches!(text, FAILED_TURN | INTERRUPTED_TURN | OVERSIZED_TURN)
}

#[must_use]
pub fn valid_trail_id(value: &str) -> bool {
    value.split_once(':').is_some_and(|(provider, hash)| {
        matches!(provider, "claude" | "codex" | "antigravity")
            && hash.len() == 24
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// How a helper classified this turn. This is a model observation; assessment
/// of actual task success is recorded separately when a judge is available.
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum DigestOutcome {
    Done,
    Partial,
    Asked,
    Stuck,
    Failed,
    Answered,
}

#[test]
fn a_conversation_is_named_by_its_client_and_a_short_lowercase_hash() {
    assert!(valid_trail_id("codex:22635b11502532f4bbc60355"));
    for malformed in [
        "",
        "codex:bad",
        "codex:22635B11502532F4BBC60355",
        "vendor:22635b11502532f4bbc60355",
        "codex:22635b11502532f4bbc6035g",
        "codex:11111111-1111-1111-1111-111111111111",
    ] {
        assert!(!valid_trail_id(malformed), "{malformed}");
    }
}
