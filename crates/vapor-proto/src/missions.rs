// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-owned Mission records shared by the daemon and workspace clients.
//! Fuel amounts use integer microfuel. Time fields use Unix seconds.
use serde::{Deserialize, Serialize};

pub mod edit;
pub mod local;

/// The original tuple is the unmarked response for ordinary passes, including
/// those launched on an older host. A private reply needs an aware wrapper.
pub type PassContext = (String, WorkClass, std::path::PathBuf, bool);

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum MissionLaunchContext {
    Ordinary(PassContext),
    Private { private_mailbox_v1: PassContext },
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkClass {
    Taste,
    Complex,
    Routine,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    Active,
    Paused,
    Ended,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MissionWake {
    At { at_secs: u64 },
    Event { key: String },
    Interval { every_secs: u64, next_at_secs: u64 },
    Question { question_id: String },
    Manual,
}

impl MissionWake {
    // The slash is outside the grammar of ordinary event keys, including
    // those saved before the host supported private replies.
    pub const MAILBOX_PREFIX: &'static str = "vapor.request.v1/";

    pub fn is_mailbox(&self) -> bool {
        matches!(self, Self::Event { key } if key.starts_with(Self::MAILBOX_PREFIX))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MissionBrief {
    pub title: String,
    pub project: String,
    pub cwd: String,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spare_capacity: Option<SpareCapacity>,
    pub work_class: WorkClass,
    pub daily_microfuel: i64,
    pub capacity_microfuel: i64,
    pub estimate_microfuel: i64,
    pub wake: MissionWake,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MissionGoal {
    pub title: String,
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_class: Option<WorkClass>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Mission {
    pub id: String,
    pub host: String,
    pub revision: u64,
    pub status: MissionStatus,
    pub brief: MissionBrief,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding_pool: Option<String>,
    pub balance_microfuel: i64,
    pub goals: Vec<MissionGoal>,
    pub last_result: Option<String>,
    /// Read projection only. Never copy derived text into the scheduling ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    pub active_run_id: Option<String>,
    pub pending_wake: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_work_class: Option<WorkClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event: Option<MissionEvent>,
}

pub fn usable_summary<'a>(text: &'a str, result: &str) -> Option<&'a str> {
    let text = text.trim();
    (!text.is_empty()
        && text.len() <= 512
        && text.len() < result.trim().len()
        && !text.starts_with("Excerpt · ")
        && !text.starts_with("Summary unavailable.")
        && text != "The first turn has no generated summary."
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')))
    .then_some(text)
}

impl Mission {
    pub fn result_summary(&self) -> Option<&str> {
        usable_summary(self.last_summary.as_deref()?, self.last_result.as_deref()?)
    }

    pub fn pass_work_class(&self) -> WorkClass {
        self.next_work_class.unwrap_or(self.brief.work_class)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MissionEvent {
    pub key: String,
    pub event_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MissionAction {
    Create {
        brief: MissionBrief,
    },
    Grant {
        microfuel: i64,
    },
    #[serde(deserialize_with = "crate::no_variant_fields")]
    Resume,
    Signal {
        key: String,
        event_id: String,
    },
    #[serde(deserialize_with = "crate::no_variant_fields")]
    Pause,
    #[serde(deserialize_with = "crate::no_variant_fields")]
    End,
    Edit {
        brief: MissionBrief,
    },
    #[serde(deserialize_with = "crate::no_variant_fields")]
    DisableSpareCapacity,
    #[serde(deserialize_with = "crate::no_variant_fields")]
    Wake,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MissionCommand {
    pub request_id: String,
    pub mission_id: String,
    pub host: String,
    pub expected_revision: u64,
    pub action: MissionAction,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MissionCheckpoint {
    pub run_id: String,
    pub result: String,
    /// The agent can supply a short account in the same pass as the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub goals: Vec<MissionGoal>,
    pub next_wake: MissionWake,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_work_class: Option<WorkClass>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MissionRun {
    pub id: String,
    pub mission_id: String,
    pub reserved_microfuel: i64,
    pub started_at_secs: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MissionList {
    pub host: String,
    pub missions: Vec<Mission>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// Whole-day fuel divided among this host's Missions using integer weights.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MissionFuelPool {
    pub id: String,
    pub host: String,
    pub revision: u64,
    pub daily_microfuel: i64,
    pub weights: std::collections::BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MissionPoolCommand {
    pub request_id: String,
    pub host: String,
    pub pool_id: String,
    pub expected_revision: u64,
    pub daily_microfuel: i64,
    pub weights: std::collections::BTreeMap<String, u32>,
}

/// Before each background launch, retain the owner's interactive fuel reserve
/// and require a fresh account forecast with an approaching reset.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpareCapacity {
    pub interactive_reserve_microfuel: i64,
    pub within_secs: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_summaries_are_shorter_single_lines_of_generated_text() {
        let result = "A".repeat(2048);
        for invalid in [
            "  ",
            "a\nb",
            "a\u{2028}b",
            "a\u{2029}b",
            "Excerpt · ok",
            "Summary unavailable. Turn failed.",
            "The first turn has no generated summary.",
            &"é".repeat(257),
        ] {
            assert_eq!(usable_summary(invalid, &result), None);
        }
        assert_eq!(usable_summary("No change", "No change"), None);
        assert_eq!(usable_summary("  Complete.  ", &result), Some("Complete."));
        assert!(usable_summary(&"é".repeat(256), &result).is_some());
    }

    const NO_ARGUMENTS: [&str; 5] = ["wake", "pause", "resume", "end", "disable_spare_capacity"];

    // spec[verify mission.compat.earlier-apps]
    #[test]
    fn argument_free_actions_keep_their_wire_bytes() {
        for kind in NO_ARGUMENTS {
            let wire = format!(r#"{{"kind":"{kind}"}}"#);
            let action: MissionAction = serde_json::from_str(&wire).unwrap();
            assert_eq!(serde_json::to_string(&action).unwrap(), wire);
        }
    }

    #[test]
    fn argument_free_actions_reject_extra_fields() {
        for kind in NO_ARGUMENTS {
            for action in [
                serde_json::json!({"kind":kind, "prompt":"Review the sample."}),
                serde_json::json!({"brief":null, "kind":kind}),
            ] {
                let command = serde_json::json!({
                    "host":"studio", "mission_id":"docs", "request_id":"save", "expected_revision":2,
                    "action":action,
                });
                assert!(
                    serde_json::from_value::<MissionCommand>(command).is_err(),
                    "{kind}"
                );
            }
        }
    }
}
