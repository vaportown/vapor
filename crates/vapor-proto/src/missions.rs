// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a mission is, what can be asked of it, and what its manager answers.
//!
//! A mission is a brief, a log, one chat, and some workers. While it is active it always has
//! a next check, and that is what keeps it from stopping. Times are Unix seconds.

use crate::TaskRecord;
use crate::home::{Client, Effort, Family, MissionAct, MissionState, Role, Secs, SessionState};
use serde::{Deserialize, Serialize};

pub mod edit;
pub mod local;

/// Whether Vapor keeps a mission going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    /// Running turns finish, and nothing new starts.
    Paused,
    /// Off the list. Reopening it brings its chat back.
    Archived,
}

/// A mission as it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionRecord {
    pub id: String,
    pub title: String,
    pub brief: String,
    /// An absolute path.
    pub folder: String,
    pub status: Status,
    /// The manager's latest line on how the work is going.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status_line: String,
    /// The manager found the brief met. It still checks, less often.
    #[serde(default)]
    pub done: bool,
    /// When Vapor looks at it again. The database refuses an active mission without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_at: Option<Secs>,
    /// A mission on a schedule starts a worker with its brief this often.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_secs: Option<u64>,
    /// When the schedule starts its next worker. `check_at` is never later than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_at: Option<Secs>,
    /// The session that the person talks to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// How many workers may be open at the same time.
    pub max_workers: u32,
    /// The models that the manager may choose. Empty means all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Family>,
    /// The newest log entry that the manager has read.
    #[serde(default)]
    pub read_to: u64,
    /// The newest log entry.
    #[serde(default)]
    pub last_line: u64,
    /// Rises with every change to the mission or its log.
    pub revision: u64,
    /// The `revision` that last changed the brief.
    pub brief_revision: u64,
    pub created: Secs,
    pub updated: Secs,
}

/// The facet that ties a session to its mission. It is part of the session's own record, so a
/// session that is resumed under a new record must take it along.
pub const FACET: &str = "vapor.mission";

pub fn facet(mission: &str, role: Role) -> serde_json::Value {
    serde_json::json!({"mission_id": mission, "role": role})
}

/// The mission that a session belongs to. Sessions from before 0.8 name no role: they all
/// did a mission's work.
pub fn mission_of(session: &TaskRecord) -> Option<(&str, Role)> {
    let facet = session.facets.get(FACET)?;
    let role = match facet["role"].as_str() {
        Some("chat") => Role::Chat,
        _ => Role::Worker,
    };
    Some((facet["mission_id"].as_str()?, role))
}

/// A session's short name within its mission: `w2`, or `chat`. A session that is opened again
/// keeps it. Sessions from before 0.8 have none.
pub fn short_name<'a>(mission: &str, session: &'a str) -> Option<&'a str> {
    session
        .strip_prefix(mission)?
        .strip_prefix('-')?
        .split('-')
        .next()
}

/// Who wrote a log entry. Stored and sent as `person`, `manager`, `vapor`, `chat`, `worker`,
/// or `mission:ID`. `Entry::session` says which session a chat or worker was.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Author {
    Person,
    Manager,
    /// Vapor's own program, without a model.
    Vapor,
    Chat,
    Worker,
    /// Another mission.
    Mission(String),
}

impl From<Author> for String {
    fn from(author: Author) -> Self {
        match author {
            Author::Person => "person".into(),
            Author::Manager => "manager".into(),
            Author::Vapor => "vapor".into(),
            Author::Chat => "chat".into(),
            Author::Worker => "worker".into(),
            Author::Mission(id) => format!("mission:{id}"),
        }
    }
}

impl TryFrom<String> for Author {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Ok(match text.as_str() {
            "person" => Self::Person,
            "manager" => Self::Manager,
            "vapor" => Self::Vapor,
            "chat" => Self::Chat,
            "worker" => Self::Worker,
            other => match other.strip_prefix("mission:") {
                Some(id) if !id.is_empty() => Self::Mission(id.into()),
                _ => return Err(format!("unknown author {other:?}")),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// The whole brief, as it was from this moment.
    Brief,
    /// What a piece of work came to.
    Result,
    Note,
    /// What the manager or the person decided, such as starting a worker.
    Decision,
    Question,
    /// A question to the person, with its answer.
    Answer,
    /// From another mission.
    Message,
    Problem,
}

/// One entry of a mission's log. The log is only ever added to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Counts from 1 within the mission.
    pub seq: u64,
    pub at: Secs,
    pub author: Author,
    pub kind: EntryKind,
    pub text: String,
    /// The session it came from or is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The same key in the same mission is written once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// One thing that the manager, the chat, or the person asks Vapor to do.
///
/// `session` is a worker's short name, such as `w2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Act {
    /// Starts a worker. It waits while the mission has as many as it may.
    Start {
        client: Client,
        model: Family,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
        brief: String,
    },
    Tell {
        session: String,
        text: String,
    },
    /// Closes a worker. Its conversation can be reopened.
    Stop {
        session: String,
    },
    /// Asks the person. Asking again with the same key changes the open question.
    Ask {
        key: String,
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
    },
    /// Takes an open question back.
    Withdraw {
        key: String,
    },
    /// Writes to the log of another mission.
    Message {
        mission: String,
        text: String,
    },
}

/// What a model turn of the manager ends with. Vapor applies all of it or none of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerAnswer {
    /// One line for the person.
    pub status: String,
    /// Such as `2026-12-23T09:00:00Z`.
    pub next_check: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Act>,
}

/// How often a mission starts a worker with its brief.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
    Off,
    /// `next` sets the time of day that every later start keeps.
    Every {
        secs: u64,
        next: Secs,
    },
}

/// What to change about a mission. Absent means unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<Family>>,
}

// ---- The commands ----

/// Where `vapor mission` sends a [`Request`].
pub const ROUTE: &str = "/v1/mission";

/// What a `vapor mission` command asks for. `mission` is an ID, or a title that only one
/// mission has. Absent, it is the mission of the session that asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Request {
    List {
        /// Archived missions too.
        all: bool,
    },
    Show {
        mission: Option<String>,
        /// How many of the newest log entries to show.
        log: u32,
    },
    /// Writes to the log of the mission that asks, or to that of another one.
    Log {
        to: Option<String>,
        kind: EntryKind,
        text: String,
        /// Sending the same key again writes nothing.
        key: String,
    },
    Edit {
        mission: Option<String>,
        edit: Edit,
    },
    Set {
        mission: Option<String>,
        act: MissionAct,
    },
    StartWorker {
        mission: Option<String>,
        brief: String,
        /// Absent, Vapor takes the person's own model, or the first one that the mission may use.
        model: Option<Family>,
        effort: Option<Effort>,
    },
    TellWorker {
        mission: Option<String>,
        worker: String,
        text: String,
    },
    StopWorker {
        mission: Option<String>,
        worker: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Missions {
        missions: Vec<Shown>,
    },
    Mission {
        mission: Box<Shown>,
    },
    /// The number of the new log entry.
    Logged {
        seq: u64,
    },
    /// The worker's short name.
    Worker {
        name: String,
    },
    Refused {
        say: String,
    },
}

/// A mission as the commands print it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    #[serde(flatten)]
    pub mission: MissionRecord,
    pub state: MissionState,
    pub workers: Vec<Worker>,
    /// The newest entries, in the order they were written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    /// Such as `w2`.
    pub name: String,
    pub model: Family,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    pub brief: String,
    /// Absent while it waits for a place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionState>,
}

// ---- The Missions before 0.8. They go once the move is in place. ----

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
