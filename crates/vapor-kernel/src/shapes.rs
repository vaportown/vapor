// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The shapes of request and entry bodies that vocabulary 1 names, as types only:
//! the mission-start request, the command request and its answer, the request
//! route's answer, a run's result, and the bodies of `effect.*`, `decision.*`, and
//! `check.reported` entries. The routes and steps that read and write them arrive in
//! later slices; [`examples`] is what the vocabulary fixture records of them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// `POST /v2/missions`: a run either exists with its start planned, or does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissionStartRequest {
    /// Required: the idempotency key, under (`root`, issuer, `request_id`).
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// A run is never kept: a client sends `false`, the default.
    #[serde(default)]
    pub kept: bool,
    /// One `session.start` body, written in the same transaction as the mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<Value>,
}

/// A command sent to a mission: `{request_id, command, args}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRequest {
    pub request_id: String,
    /// `family.verb` or `family.verb@major`.
    pub command: String,
    pub args: Value,
}

/// The first answer to an admitted command (202): the mission, the entry's
/// reference `req/<request_id>`, the admission state, and the request id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAccepted {
    pub mission: String,
    pub entry: String,
    pub state: AdmissionState,
    pub request_id: String,
}

/// What admission did with a command: it is in the mission's mailbox and nothing
/// has happened outside yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionState {
    Queued,
}

/// The first answer to `POST /v2/missions`: the run's mission, its start's
/// session, and the request id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionStartAccepted {
    pub mission: String,
    pub session: Option<String>,
    pub request_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryRouteState {
    Pending,
    Done,
    Dropped,
}

/// The request route's answer: where a request's entry and its effect stand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRoute {
    pub entry: EntryRouteState,
    pub step: Option<u64>,
    pub effect: Option<RouteEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteEffect {
    pub key: String,
    /// `planned`, `started`, `ok`, `failed`, or `unknown`.
    pub state: String,
    pub reason: Option<String>,
    pub result: Option<Value>,
}

/// A run's result, readable after the mission ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    /// `finished`, `failed`, or `stopped`.
    pub outcome: String,
    /// The final answer, up to 64 KiB.
    pub final_answer: Option<String>,
    pub summary: Option<String>,
    pub start: RunStart,
    pub ended_at: Option<u64>,
}

/// The fate of the run's own start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStart {
    pub state: String,
    pub reason: Option<String>,
}

/// The body of an `effect.ok`, `effect.failed`, or `effect.unknown` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectEntryBody {
    pub key: String,
    pub command: String,
    pub reason: Option<String>,
    pub result: Option<Value>,
    /// The effect's `once` key, if it had one.
    pub once: Option<String>,
    pub settled_at_ms: u64,
}

/// The body of a `decision.answered` or `decision.expired` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionEntryBody {
    pub decision: String,
    pub kind: String,
    pub choice: Option<String>,
    pub stage: String,
    pub by: String,
    /// The `once` of the effect it is about, for an `uncertain_outcome`.
    pub about_once: Option<String>,
    /// The `once` of the `decision.ask` that asked it.
    pub asked_once: Option<String>,
}

/// The body of a `check.reported` event: `child` and `at_ms` come from the arrival
/// path and the admission time, never from what the session sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReported {
    pub child: String,
    pub verdict: Verdict,
    /// Up to 600 characters.
    pub note: Option<String>,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Done,
    Passed,
    Failed,
    Blocked,
}

/// One example of each shape, as the fixture records it.
#[must_use]
pub fn examples() -> Value {
    let start = MissionStartRequest {
        request_id: "r-1".to_owned(),
        definition: Some(crate::vocabulary::DEFAULT_DEFINITION.to_owned()),
        name: Some("fix-tests".to_owned()),
        prompt: Some(json!({ "text": "Fix the failing test." })),
        project: None,
        kept: false,
        start: Some(json!({
            "prompt": { "from": "mission" },
            "child": { "name": "fix-1", "template": "fix" },
            "permissions": ["reviewed", "ask"],
        })),
    };
    let command = CommandRequest {
        request_id: "r-2".to_owned(),
        command: "session.prompt@1".to_owned(),
        args: json!({ "session": "session/s1", "text": "Continue.", "when": "turn_end" }),
    };
    let accepted = CommandAccepted {
        mission: "m_1".to_owned(),
        entry: "req/r-2".to_owned(),
        state: AdmissionState::Queued,
        request_id: "r-2".to_owned(),
    };
    let created = MissionStartAccepted {
        mission: "m_2".to_owned(),
        session: Some("session/s2".to_owned()),
        request_id: "r-1".to_owned(),
    };
    let route = RequestRoute {
        entry: EntryRouteState::Done,
        step: Some(3),
        effect: Some(RouteEffect {
            key: "fx=1:3.0".to_owned(),
            state: "ok".to_owned(),
            reason: None,
            result: Some(json!({ "session": "session/s2" })),
        }),
    };
    let result = RunResult {
        outcome: "finished".to_owned(),
        final_answer: Some("Done.".to_owned()),
        summary: None,
        start: RunStart {
            state: "ok".to_owned(),
            reason: None,
        },
        ended_at: Some(1_000),
    };
    let effect = EffectEntryBody {
        key: "fx=1:3.0".to_owned(),
        command: "session.start".to_owned(),
        reason: None,
        result: Some(json!({ "session": "session/s2" })),
        once: Some("attempt-1".to_owned()),
        settled_at_ms: 1_000_000,
    };
    let decision = DecisionEntryBody {
        decision: "decision/d_1".to_owned(),
        kind: "question".to_owned(),
        choice: Some("yes".to_owned()),
        stage: "person".to_owned(),
        by: "person".to_owned(),
        about_once: None,
        asked_once: Some("ask-1".to_owned()),
    };
    let check = CheckReported {
        child: "fix-1".to_owned(),
        verdict: Verdict::Passed,
        note: Some("All tests pass.".to_owned()),
        at_ms: 1_000_000,
    };
    json!({
        "mission_start_request": start,
        "command_request": command,
        "command_accepted": accepted,
        "mission_start_accepted": created,
        "request_route": route,
        "run_result": result,
        "effect_entry": effect,
        "decision_entry": decision,
        "check_reported": check,
    })
}
