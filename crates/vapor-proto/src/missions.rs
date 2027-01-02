// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a mission is, what can be asked of it, and what its manager answers.
//!
//! A mission is a brief, a log, one chat, and some workers. While it is active it always has
//! a next check, and that is what keeps it from stopping. Times are Unix seconds.

pub mod repairs;

use crate::TaskRecord;
use crate::home::{
    Client, Effort, Family, MissionAct, MissionFuel, MissionState, Role, Secs, SessionState,
};
use crate::verification::Requirement;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

/// Only the definitions survive a restart. The daemon reads the results again
/// from Field before it can accept completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub required: Vec<Requirement>,
    pub problem: Option<String>,
}

impl Checks {
    pub fn ids(&self) -> String {
        self.required
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn summary(&self) -> String {
        match &self.problem {
            Some(why) => format!("Required checks ({}) · {why}", self.ids()),
            None => format!("Required checks passed ({})", self.ids()),
        }
    }
}

/// [missions.turn] Apply the same limits before sending and pinning a list.
pub fn check_ids(ids: &[String]) -> Result<(), &'static str> {
    if !(1..=16).contains(&ids.len()) {
        return Err("Choose 1 to 16 project checks.");
    }
    for (i, id) in ids.iter().enumerate() {
        if !crate::field::valid_topic(id) {
            return Err("Write the project check IDs separated by commas, such as dns,build.");
        }
        if ids[..i].contains(id) {
            return Err("List each project check once.");
        }
    }
    Ok(())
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
    /// A mission's own starting effort, independent of the default for new sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The most fuel that it may use in seven days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// When set, Vapor shuts the mission off once the brief is met, and asks before going past
    /// any check or time bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_stop: Option<StopPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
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
/// A one-pass mission worker must ask the service for its own subscription
/// before the client has a wrapper registration.
pub const SPARE: &str = "vapor.mission.spare";

/// [missions.reserve] Older wrappers must refuse the command before
/// choosing an ordinary login. Keep the client's usual invocation intact.
pub const SPARE_WRAPPERS: [(&str, crate::ProviderKind); crate::ProviderKind::ALL.len()] = [
    ("mission-claude", crate::ProviderKind::Claude),
    ("mission-codex", crate::ProviderKind::Codex),
    ("mission-agy", crate::ProviderKind::Antigravity),
    ("mission-grok", crate::ProviderKind::Grok),
];

pub fn facet(mission: &str, role: Role) -> serde_json::Value {
    facet_in(mission, role, None)
}

/// Like [`facet`], recording the mission's own folder when Vapor created a worktree for its
/// worker.
pub fn facet_in(mission: &str, role: Role, folder: Option<&str>) -> serde_json::Value {
    match folder.filter(|folder| !folder.is_empty()) {
        Some(folder) => serde_json::json!({"mission_id": mission, "role": role, "folder": folder}),
        None => serde_json::json!({"mission_id": mission, "role": role}),
    }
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

/// The mission's own folder recorded on a worker session started in a Vapor-managed worktree.
pub fn mission_folder(session: &TaskRecord) -> Option<&str> {
    session
        .facets
        .get(FACET)?
        .get("folder")?
        .as_str()
        .filter(|folder| !folder.is_empty())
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
/// `agent:ID`, or `mission:ID`. `Entry::session` says which session a chat or worker was.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Author {
    Person,
    /// The ordinary session that started a mission.
    Agent(String),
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
            Author::Agent(id) => format!("agent:{id}"),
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
            other => match other.split_once(':') {
                Some(("agent", id)) if !id.is_empty() => Self::Agent(id.into()),
                Some(("mission", id)) if !id.is_empty() => Self::Mission(id.into()),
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

/// In an [`EntryKind::Answer`], this and the person's words follow the question.
pub const ANSWER: &str = "Answer: ";
/// This follows a question that the person closed.
pub const NO_ANSWER: &str = "The person closed this question without an answer.";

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

impl Entry {
    /// The most text a mission log entry can hold, in bytes.
    pub const MAX_BYTES: usize = 64 * 1024;

    /// Who wrote it, in the words of `vapor mission`: `person`, `manager`, or the name that a
    /// worker has in the commands, such as `w2`.
    pub fn by(&self, mission: &str) -> String {
        let session = self.session.as_deref();
        match session.and_then(|session| short_name(mission, session)) {
            Some(name) if self.author == Author::Worker => name.into(),
            _ => self.author.clone().into(),
        }
    }
}

/// [missions.stop] A report can name work outside its brief. Only an
/// accepted repair holds the owner's completion open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Reported,
    Open,
    Deferred,
    Verified,
    /// Only a receipt from the person can transfer an accepted repair.
    Transferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub priority: Priority,
    pub title: String,
    pub state: Disposition,
    /// A next step, reason for deferral, or verification evidence.
    pub detail: String,
    /// A link is written at both ends in the same transaction. Only the
    /// receiving mission can change the disposition after accepting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

pub type Findings = BTreeMap<String, Finding>;

/// [missions.stop] The manager counts its report independently of the
/// entries it could fit in one answer. Include every disposition.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingTotals {
    pub p0: u32,
    pub p1: u32,
}

/// One thing that the manager, the chat, or the person asks Vapor to do.
///
/// `session` is a worker's short name, such as `w2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Act {
    Watch {
        rule: Box<crate::watches::Rule>,
    },
    Wait {
        rule: Box<crate::watches::Rule>,
    },
    Cancel {
        key: String,
    },
    Track {
        key: String,
        state: String,
        evidence: String,
        next: String,
    },
    Finding {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<Priority>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        state: Disposition,
        detail: String,
    },
    Repair {
        key: String,
        stage: repairs::Stage,
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pr: Option<String>,
    },
    /// Correct an earlier estimate. This never removes a recorded finding.
    CorrectCount {
        reason: String,
    },
    Signal {
        name: String,
        key: String,
    },
    /// A manager can offer one independent assignment for spare usage.
    /// It is optional and creates no ordinary queue entry.
    Scale {
        by: ScaleBy,
        client: Client,
        model: Family,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
        brief: String,
    },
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
    /// Required for completion. An older answer can still report progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totals: Option<FindingTotals>,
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

/// [missions.stop] [missions.limit] A worker instruction can quote a whole
/// setting. Only a decision from the mission editor changes the policy.
pub mod edit_log {
    pub const REPLACED_PLAN: &str = "Replaced the mission plan.";
    pub const CLEARED_CHECKS: &str = "Removed the required project checks.";
    pub const REQUIRED_CHECKS: &str = "Required project checks (";
    pub const CHANGED_TITLE: &str = "Changed the title.";
    pub const CHANGED_FOLDER: &str = "Changed the folder.";
    pub const CHANGED_SCHEDULE: &str = "Changed the schedule.";
    pub const CHANGED_WORKER_LIMIT: &str = "Changed the worker limit.";
    pub const CHANGED_MODELS: &str = "Changed the allowed models.";

    /// The editor puts the fuel limit and auto-stop last, in that order.
    /// Stop at the first other line, even if a later sentence quotes a setting.
    pub(super) fn policies(text: &str) -> impl Iterator<Item = &str> {
        text.split_inclusive(". ")
            .map(str::trim_end)
            .skip_while(|s| {
                matches!(
                    *s,
                    REPLACED_PLAN
                        | CLEARED_CHECKS
                        | CHANGED_TITLE
                        | CHANGED_FOLDER
                        | CHANGED_SCHEDULE
                        | CHANGED_WORKER_LIMIT
                        | CHANGED_MODELS
                ) || (s.starts_with(REQUIRED_CHECKS) && s.ends_with(")."))
            })
    }
}

/// The most fuel that a mission may use in seven days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Off,
    Fuel(u32),
}

impl Limit {
    pub const fn fuel(self) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Fuel(fuel) => Some(fuel),
        }
    }

    /// Whether a mission with the limit `old` may use more with this one.
    pub fn raises(self, old: Option<u32>) -> bool {
        old.is_some_and(|old| self.fuel().is_none_or(|new| new > old))
    }

    /// A whole number of fuel, also with commas between its thousands. `10,5` could mean 10.5
    /// or 105, so it is no number.
    pub fn read(words: &str) -> Option<u32> {
        let words = words.trim();
        let (first, rest) = words.split_once(',').unwrap_or((words, ""));
        let digits = |group: &str| group.bytes().all(|b| b.is_ascii_digit());
        let thousands = |group: &str| group.len() == 3 && digits(group);
        let clear = match words.contains(',') {
            true => first.len() <= 3 && !first.starts_with('0') && rest.split(',').all(thousands),
            false => true,
        };
        let fuel = words.replace(',', "").parse().ok();
        fuel.filter(|fuel| clear && !first.is_empty() && digits(first) && *fuel > 0)
    }

    /// What a mission's log says when somebody sets this limit.
    pub fn logged(self) -> String {
        match self {
            Self::Off => Self::TOOK_AWAY.into(),
            Self::Fuel(fuel) => format!("{}{fuel}{}", Self::SET, Self::UNIT),
        }
    }

    /// Whether an entry of the log says so, maybe among other changes.
    pub fn is_logged(text: &str) -> bool {
        edit_log::policies(text)
            .next()
            .is_some_and(Self::is_setting)
    }

    fn is_setting(text: &str) -> bool {
        text == Self::TOOK_AWAY
            || text
                .strip_prefix(Self::SET)
                .and_then(|setting| setting.strip_suffix(Self::UNIT))
                .is_some_and(|amount| amount.parse::<u32>().is_ok())
    }

    const SET: &str = "Set the limit to ";
    const UNIT: &str = " fuel in seven days.";
    const TOOK_AWAY: &str = "Took the limit away.";
}

/// Bounds for a mission that shuts itself off once its brief is met.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StopPolicy {
    /// Pause and ask the person after this many manager checks without finishing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_checks: Option<u32>,
    /// Pause and ask the person once this Unix time passes without finishing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Secs>,
}

impl StopPolicy {
    /// The last second of a mission is the one before its deadline.
    pub fn expired(self, now: Secs) -> bool {
        self.until.is_some_and(|at| at <= now)
    }

    /// A report cannot release a separate stop or a question about that stop.
    pub fn holds_report(self, checks: u64, decided_or_asked: bool) -> bool {
        decided_or_asked || self.max_checks.is_some_and(|max| checks >= u64::from(max))
    }

    /// The command reads the same stop counters the store checks on resume.
    pub fn blocks_report_resume(self, progress: &serde_json::Value, now: Secs) -> bool {
        let stop = &progress["stop"];
        self.expired(now)
            || self.holds_report(
                stop["checks"].as_u64().unwrap_or(0),
                !stop["asked"].is_null() || !stop["outcome"].is_null(),
            )
    }
}

/// A change to an optional auto-stop bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound<T> {
    Set(T),
    Off,
}

/// Whether a mission stops automatically when its brief is met, or a partial update to its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoStop {
    Off,
    WhenDone {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_checks: Option<Bound<u32>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Bound<Secs>>,
    },
}

impl AutoStop {
    /// Builds a full replacement for `policy`, clearing any bound left `None`.
    pub const fn when_done(policy: StopPolicy) -> Self {
        Self::WhenDone {
            max_checks: Some(match policy.max_checks {
                Some(n) => Bound::Set(n),
                None => Bound::Off,
            }),
            until: Some(match policy.until {
                Some(at) => Bound::Set(at),
                None => Bound::Off,
            }),
        }
    }

    /// Applies this update to `current`, preserving bounds that were left unspecified.
    pub fn apply(self, current: Option<StopPolicy>) -> Option<StopPolicy> {
        match self {
            Self::Off => None,
            Self::WhenDone { max_checks, until } => {
                let mut next = current.unwrap_or_default();
                if let Some(bound) = max_checks {
                    next.max_checks = match bound {
                        Bound::Set(n) => Some(n),
                        Bound::Off => None,
                    };
                }
                if let Some(bound) = until {
                    next.until = match bound {
                        Bound::Set(at) => Some(at),
                        Bound::Off => None,
                    };
                }
                Some(next)
            }
        }
    }

    /// Whether applying `self` to `old` turns auto-stop off or relaxes an active bound.
    pub fn loosens(self, old: Option<StopPolicy>) -> bool {
        let Some(old) = old else {
            return false;
        };
        let Some(new) = self.apply(Some(old)) else {
            return true;
        };
        let more_checks = old
            .max_checks
            .is_some_and(|old| new.max_checks.is_none_or(|new| new > old));
        let later_deadline = old
            .until
            .is_some_and(|old| new.until.is_none_or(|new| new > old));
        more_checks || later_deadline
    }

    /// What a mission's log says when somebody changes auto-stop to `policy`.
    pub fn logged_policy(policy: Option<StopPolicy>) -> String {
        match policy {
            None => Self::TOOK_AWAY.into(),
            Some(policy) => {
                let mut parts = Vec::new();
                if let Some(max) = policy.max_checks {
                    let word = if max == 1 { "check" } else { "checks" };
                    parts.push(format!("at most {max} {word}"));
                }
                if let Some(until) = policy.until {
                    parts.push(format!("until {until}"));
                }
                if parts.is_empty() {
                    format!("{}.", Self::SET)
                } else {
                    format!("{} ({}).", Self::SET, parts.join(", "))
                }
            }
        }
    }

    /// Whether an entry of the log says so, maybe among other changes.
    pub fn is_logged(text: &str) -> bool {
        edit_log::policies(text)
            .find(|change| !Limit::is_setting(change))
            .is_some_and(|change| {
                change == Self::TOOK_AWAY
                    || change.strip_prefix(Self::SET).is_some_and(|tail| {
                        tail == "." || (tail.starts_with(" (") && tail.ends_with(")."))
                    })
            })
    }

    const SET: &str = "Set auto-stop when done";
    const TOOK_AWAY: &str = "Turned auto-stop off.";
}

/// The manager's final result after an automatic stop.
pub const LIFECYCLE: &str = "lifecycle";

/// A progress notice never asserts completion.
pub const PROGRESS_REPORT: &str = "progress-report";

/// Older readers require an integer here. They must refuse a planned row
/// rather than silently discard its wake condition or report time on save.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum TurnCount {
    Ordinary(u64),
    Planned {
        planned: u64,
    },
    Watched {
        watched: u64,
    },
    /// A scheduler that cannot track an open finding must leave it alone.
    Findings {
        findings: u64,
    },
    /// Older schedulers cannot preserve standing acceptance or review times.
    FollowUp {
        follow_up: u64,
    },
    /// Until the worker starts, the scheduler must recheck spare capacity.
    Scaling {
        scaling: u64,
    },
}

impl TurnCount {
    pub fn read<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        Ok(match Self::deserialize(d)? {
            Self::Ordinary(n)
            | Self::Planned { planned: n }
            | Self::Watched { watched: n }
            | Self::Findings { findings: n }
            | Self::FollowUp { follow_up: n }
            | Self::Scaling { scaling: n } => n,
        })
    }
}

/// Choices made at setup. Defaults preserve the behavior of an unplanned mission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Plan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watches: Option<Box<crate::watches::Watches>>,
    pub target: Option<u32>,
    pub flex_secs: u64,
    pub report_at: Option<Secs>,
    pub judge: bool,
    pub judge_model: Option<Family>,
    pub judge_effort: Option<Effort>,
    pub github_run: Option<String>,
    pub notify_only: bool,
}

/// Creation is atomic. Older daemons must reject a start with these settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Launch {
    /// A retry shifts a relative first tick. An explicit --next must match.
    pub relative_start: bool,
    pub plan: Plan,
    pub schedule: Option<Schedule>,
    pub limit: Option<u32>,
}

impl Launch {
    pub fn check(&self, now: Secs) -> Result<(), String> {
        if let Some(Schedule::Every { secs, next }) = self.schedule
            && (!(60..=366 * 86_400).contains(&secs) || next <= now || next > 253_402_300_799)
        {
            return Err(
                "Choose a future start and an interval between a minute and a year.".into(),
            );
        }
        self.plan.check(
            now,
            matches!(self.schedule, Some(Schedule::Every { .. })),
            self.limit,
        )
    }
}

impl Plan {
    /// [missions.stop] A manual pause can outlast a deadline. A completed
    /// notification also writes a report, but it finishes the GitHub wait.
    pub fn reported_deadline(&self, reported_at: Option<Secs>, observed: bool) -> Option<Secs> {
        let report = reported_at?;
        self.report_at
            .filter(|at| *at <= report && !(self.notify_only && observed))
    }

    pub fn quiet_start(&self) -> bool {
        self.notify_only
            || self
                .watches
                .as_deref()
                .is_some_and(|w| !w.watch.is_empty() || !w.wait.is_empty())
    }

    pub fn turns(&self, count: u64) -> TurnCount {
        if self.watches.is_some() {
            TurnCount::Watched { watched: count }
        } else if *self == Self::default() {
            TurnCount::Ordinary(count)
        } else {
            TurnCount::Planned { planned: count }
        }
    }

    pub fn check(&self, now: Secs, scheduled: bool, limit: Option<u32>) -> Result<(), String> {
        if let Some(watches) = &self.watches {
            watches.check()?;
            if self.github_run.is_some() || self.notify_only {
                return Err("Use a named GitHub watch alongside other sources. Leave out --github-run and --notify-only.".into());
            }
            if watches
                .watch
                .iter()
                .chain(&watches.wait)
                .any(|r| r.until != 0 && r.until <= now)
            {
                return Err("Choose a future expiry for each watch.".into());
            }
        }
        if self.target == Some(0)
            || limit == Some(0)
            || self.target.zip(limit).is_some_and(|(t, l)| t > l)
        {
            return Err("Choose a positive fuel target at or below the weekly limit.".into());
        }
        if self.flex_secs > 0
            && (self.target.is_none() || !(60..=604_800).contains(&self.flex_secs))
        {
            return Err("Use --flex with --target and choose a minute to a week.".into());
        }
        if self
            .report_at
            .is_some_and(|t| t <= now || t > 253_402_300_799)
        {
            return Err("Choose a future report time.".into());
        }
        if !self.judge && (self.judge_model.is_some() || self.judge_effort.is_some()) {
            return Err("Use --judge to choose a model or effort for each check.".into());
        }
        if self.judge && !scheduled {
            return Err("Use --judge with --every.".into());
        }
        if self.judge_model.is_some_and(|f| {
            !matches!(
                f,
                Family::Sonnet | Family::Opus | Family::Astra | Family::Sol
            )
        }) || self
            .judge_effort
            .is_some_and(|e| !matches!(e, Effort::Low | Effort::Medium | Effort::High))
        {
            return Err(
                "Choose sonnet, opus, sol, or astra and low, medium, or high effort for checks."
                    .into(),
            );
        }
        if self.github_run.is_some() && scheduled {
            return Err("Choose one wake source, --github-run or --every.".into());
        }
        if self.notify_only && self.github_run.is_none() {
            return Err("Use --notify-only with --github-run.".into());
        }
        Ok(())
    }
}

/// What to change about a mission. Absent means unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    /// A full replacement, never a merge that could leave an old gate armed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_stop: Option<AutoStop>,
    /// Empty removes the requirement. Omission keeps the pinned definitions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_checks: Option<Vec<String>>,
}

// ---- The commands ----

/// Where `vapor mission` sends a [`Request`].
pub const ROUTE: &str = "/v1/mission";

/// Distinguish intentional repeats of the same brief in the same folder.
pub fn check_start_key(key: &str) -> Result<(), String> {
    if (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        Ok(())
    } else {
        Err("Use 1 to 128 letters (A–Z or a–z), digits, dots, underscores, or hyphens for the mission key.".into())
    }
}

/// Canonical default brief for Vapor Shepherd missions.
pub const SHEPHERD_BRIEF: &str = include_str!("shepherd.txt");

/// The initial settings of a Shepherd mission. A retry keeps any later edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shepherd {
    pub model: Family,
    pub every_secs: u64,
}

impl Default for Shepherd {
    fn default() -> Self {
        Self {
            model: Family::Sol,
            every_secs: 2 * 3600,
        }
    }
}

impl Shepherd {
    pub const EFFORT: Effort = Effort::Low;
    pub const WORKERS: u32 = 1;

    pub fn check(self) -> Result<(), &'static str> {
        if !matches!(
            self.model,
            Family::Sol | Family::Sonnet | Family::Opus | Family::Neon
        ) {
            return Err("Choose sol, sonnet, opus, or neon for Shepherd.");
        }
        if !(60..=366 * 86_400).contains(&self.every_secs) {
            return Err("Choose an interval between one minute and one year.");
        }
        Ok(())
    }
}

/// What a `vapor mission` command asks for. `mission` is an ID, or a title that only one
/// mission has. Absent, it is the mission of the session that asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Request {
    Route {
        from: String,
        to: String,
        prefix: String,
        action: repairs::RouteAction,
    },
    Take {
        mission: Option<String>,
        from: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replace_owner: Option<String>,
        keys: Vec<String>,
    },
    Arrange {
        mission: Option<String>,
        action: Act,
    },
    /// A separate verb makes older daemons refuse the whole start. They could
    /// otherwise ignore the schedule and start at the person's default effort.
    Shepherd {
        folder: String,
        brief: String,
        schedule: Shepherd,
    },
    Create {
        brief: String,
        folder: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_stop: Option<StopPolicy>,
    },
    CreatePlanned {
        brief: String,
        folder: String,
        key: Option<String>,
        auto_stop: Option<StopPolicy>,
        require_checks: Vec<String>,
        launch: Launch,
    },
    /// A daemon without project checks must refuse the entire request.
    CreateChecked {
        brief: String,
        folder: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_stop: Option<StopPolicy>,
        require_checks: Vec<String>,
    },
    List {
        /// Archived missions too.
        all: bool,
        /// Older daemons ignore this key and return full records.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        summary: bool,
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
    Route {
        from: String,
        to: String,
        prefix: String,
        action: repairs::RouteAction,
        eligible: Vec<String>,
        held: Vec<(String, repairs::Alert)>,
    },
    Missions {
        missions: Vec<Shown>,
    },
    Summaries {
        missions: Vec<MissionCheckIn>,
    },
    Mission {
        mission: Box<Shown>,
    },
    /// [missions.chat] Nothing has changed until the person approves.
    Proposed {
        mission: String,
        notification: String,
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

/// [missions.list] Allowlist the fields for a check-in. This reply never
/// contains a mission folder, assignment, brief, question, or raw log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionCheckIn {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub state: MissionState,
    pub done: bool,
    pub check_at: Option<Secs>,
    pub run_at: Option<Secs>,
    pub report_at: Option<Secs>,
    pub paused_for_report_at: Option<Secs>,
    pub pause: Option<PauseReason>,
    pub until: Option<Secs>,
    pub checks_passed: Option<bool>,
    pub checks_summary: Option<String>,
    pub updated: Secs,
    pub brief_revision: u64,
    pub last_line: u64,
    pub read_through: u64,
    pub open_request: Option<bool>,
    pub failures: Option<u64>,
    pub rejected_action_limit: Option<u64>,
    pub working: usize,
    pub headline: String,
    pub summary: MissionSummary,
    pub expected_findings: Option<FindingTotals>,
    pub findings_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repairs: Option<repairs::RepairTotals>,
}

/// A paused schedule alone says nothing about who paused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    Complete,
    Report,
    StopLimit,
    Failed,
}

/// [missions.reserve] More work can fit alongside the current work, or before
/// the next review. Neither changes a schedule or a worker limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleBy {
    Parallel,
    Earlier,
}

/// A display hint, never permission to start a worker. No assignment,
/// login, or forecast history goes into a mission summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Scaling {
    /// Work history suggests a way to scale. No assignment is available.
    Possible { parallel: bool },
    /// A manager identified work. All checks still apply at launch.
    Offered {
        by: ScaleBy,
        until: Secs,
        #[serde(default = "one_assignment")]
        count: u32,
    },
    /// This worker was admitted with spare weekly usage.
    Working {
        by: ScaleBy,
        worker: u32,
        #[serde(default = "one_assignment")]
        running: u32,
        #[serde(default)]
        offered: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Secs>,
    },
}

fn one_assignment() -> u32 {
    1
}

impl Scaling {
    pub fn offers_until(self) -> Option<Secs> {
        match self {
            Self::Offered { until, .. } => Some(until),
            Self::Working { until, .. } => until,
            Self::Possible { .. } => None,
        }
    }

    pub fn current(self, now: Secs) -> bool {
        !matches!(self, Self::Offered { until, .. } if until <= now)
    }
}

/// [missions.reserve] Why the scheduler left an offer waiting on its
/// last pass. This is advisory and contains no account information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleWait {
    Settings,
    Regular,
    Slot,
    Mission,
    Machine,
    Forecast,
    Login,
    Reserved,
    OtherMission,
}

/// [missions.list] The list shows new activity without changing the saved status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MissionSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scalable: Option<Scaling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale_wait: Option<ScaleWait>,
    /// The most recent accepted review of this brief, independent of any
    /// later worker report, status warning, or change to the schedule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<MissionReview>,
    /// A gap or a record this version cannot verify. Never show new
    /// reports as current when the history cannot establish their scope.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<MissionActivity>,
    /// The latest report the manager hasn't read, independent of the log page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<MissionReport>,
    /// The other kind of report in the same unread range. A result from one
    /// worker does not clear a problem from another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier: Option<MissionReport>,
    /// An objective can wait for evidence while other work continues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objectives: Option<ObjectiveSummary>,
    /// An operational warning takes the row. Keep the report in the details.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub status_first: bool,
}

// As with Home's live session rows, a newer daemon can describe activity
// this client can't show. Drop just that hint. Scheduling stays strict.
impl<'de> Deserialize<'de> for MissionSummary {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let serde_json::Value::Object(mut fields) = serde_json::Value::deserialize(d)? else {
            return Ok(Self::default());
        };
        let scalable = fields
            .remove("scalable")
            .and_then(|v| serde_json::from_value::<Scaling>(v).ok())
            .filter(|s| match s {
                Scaling::Possible { .. } => true,
                Scaling::Working {
                    worker,
                    running,
                    offered,
                    until,
                    ..
                } => {
                    *worker > 0
                        && *running > 0
                        && *running <= *worker
                        && ((*offered == 0 && until.is_none())
                            || (*offered > 0 && until.is_some_and(|t| t > 0)))
                }
                Scaling::Offered { until, count, .. } => *until > 0 && *count > 0,
            });
        let activity = fields
            .remove("activity")
            .and_then(|v| serde_json::from_value(v).ok());
        let review = fields
            .remove("review")
            .and_then(|v| serde_json::from_value::<MissionReview>(v).ok())
            .filter(MissionReview::valid);
        let incomplete = fields.get("incomplete").is_some_and(|v| v != false);
        let mut report = |key: &str| {
            fields
                .remove(key)
                .and_then(|v| serde_json::from_value::<MissionReport>(v).ok())
                .filter(|r| {
                    matches!(r.kind, EntryKind::Result | EntryKind::Problem)
                        && r.seq != 0
                        && !r.text.trim().is_empty()
                        && !r.by.trim().is_empty()
                })
        };
        let latest = report("latest").filter(|_| !incomplete);
        let earlier = report("earlier").filter(|r| {
            latest
                .as_ref()
                .is_some_and(|last| last.kind != r.kind && last.seq > r.seq)
        });
        let objectives = fields
            .remove("objectives")
            .and_then(|v| serde_json::from_value::<ObjectiveSummary>(v).ok())
            .filter(ObjectiveSummary::valid);
        let status_first = latest.is_some()
            && fields
                .get("status_first")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        let scale_wait = scalable
            .and_then(Scaling::offers_until)
            .and_then(|_| fields.remove("scale_wait"))
            .and_then(|v| serde_json::from_value(v).ok());
        Ok(Self {
            scale_wait,
            scalable,
            activity,
            review,
            incomplete,
            latest,
            earlier,
            objectives,
            status_first,
        })
    }
}

impl MissionSummary {
    pub fn is_empty(&self) -> bool {
        self.scalable.is_none()
            && self.activity.is_none()
            && self.review.is_none()
            && !self.incomplete
            && self.latest.is_none()
            && self.objectives.is_none()
    }

    pub fn reports(&self) -> impl Iterator<Item = &MissionReport> {
        self.latest.iter().chain(&self.earlier)
    }
}

/// What the mission waits for between turns. The scheduler only uses [`Status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionActivity {
    Landing,
    #[serde(alias = "blocked")]
    ManagerReview,
    Scheduled,
}

/// [missions.list] A review is descriptive. It supplies no authority to
/// schedule work, advance the cursor, or mark a brief complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionReview {
    pub at: Secs,
    pub brief_revision: u64,
    pub read_through: u64,
    /// A repeated headline may not add a new line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub headline: String,
}

impl MissionReview {
    pub fn valid(&self) -> bool {
        !self.headline.trim().is_empty() && self.seq != Some(0)
    }
}

/// [missions.recover] A scheduled worker tick cannot replace the manager's
/// investigation. Apply the same rule when resuming a saved report.
pub fn objective_needs_review(state: &str, unchanged: u64) -> bool {
    matches!(state, "blocked" | "uncertain")
        || (matches!(state, "open" | "working") && unchanged >= 2)
}

/// Only the currently tracked objectives. Completed entries can age out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveSummary {
    pub done: usize,
    pub remaining: usize,
    pub waiting: usize,
    pub uncertain: usize,
    /// A recorded next step, independent of the latest report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<ObjectiveStep>,
}

impl ObjectiveSummary {
    fn valid(&self) -> bool {
        (1..=16).contains(&self.done.saturating_add(self.remaining))
            && self.waiting.saturating_add(self.uncertain) <= self.remaining
            && self.step.as_ref().is_none_or(|s| {
                self.remaining > 0 && !s.key.trim().is_empty() && !s.next.trim().is_empty()
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveStep {
    pub key: String,
    /// The manager's evidence, distinct from a worker's later report.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
    pub next: String,
    /// Manager turns since the evidence last changed, including omitted turns.
    pub unchanged: u32,
    pub changed_at: Secs,
}

/// A redacted excerpt. The sequence number points to the full log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionReport {
    pub seq: u64,
    pub at: Secs,
    pub by: String,
    pub kind: EntryKind,
    pub text: String,
}

/// A mission as the commands print it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    #[serde(default, skip_serializing_if = "MissionSummary::is_empty")]
    pub summary: MissionSummary,
    /// Earlier counts that exceed the saved records, even after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_findings: Option<FindingTotals>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub findings: Findings,
    #[serde(default, skip_serializing_if = "repairs::FollowUp::is_empty")]
    pub follow_up: repairs::FollowUp,
    /// Current state of each linked mission that Vapor could read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, MissionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<serde_json::Value>,
    #[serde(flatten)]
    pub mission: MissionRecord,
    pub state: MissionState,
    /// Absent until Vapor has counted something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel: Option<MissionFuel>,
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
    /// Such as `waits for w1`, while it isn't open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionState>,
}
