// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local-person Mission edits. The helper can suggest values only. The
//! reviewed values and the authority to apply them stay on the owning host.
use super::{Mission, MissionBrief, MissionStatus, MissionWake};
use serde::{Deserialize, Serialize};

pub const MAX_PROMPT_BYTES: usize = 4096;
pub const MAX_MICROFUEL: u64 = 3_000_000;
pub const TIMEOUT_SECS: u64 = 60;
pub const MAX_REQUEST: usize = 32 * 1024;
pub const MAX_RESPONSE: usize = 64 * 1024;

pub fn capabilities() -> serde_json::Value {
    serde_json::json!({"feature":"mission-edit-v1", "max_prompt_bytes":MAX_PROMPT_BYTES,
        "max_microfuel":MAX_MICROFUEL,"timeout_secs":TIMEOUT_SECS})
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub host: String,
    pub id: String,
    pub revision: u64,
    pub request_id: String,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Preview { prompt: String },
    Apply { proposal_id: String },
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mission edit").finish_non_exhaustive()
    }
}

fn token(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn text(s: &str, limit: usize, multiline: bool) -> bool {
    !s.trim().is_empty() && s.len() <= limit && s.chars().all(|c| {
        (multiline && matches!(c, '\n' | '\t')) ||
        (!c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    })
}

impl Request {
    pub fn valid_prompt(prompt: &str) -> bool {
        text(prompt, MAX_PROMPT_BYTES, true)
    }

    pub fn valid(&self) -> bool {
        token(&self.request_id)
            && text(&self.host, 256, false)
            && text(&self.id, 256, false)
            && self.revision < i64::MAX as u64
            && match &self.action {
                Action::Preview { prompt } => Self::valid_prompt(prompt),
                Action::Apply { proposal_id } => token(proposal_id),
            }
    }

    pub fn matches(&self, mission: &Mission) -> bool {
        self.host == mission.host && self.id == mission.id && self.revision == mission.revision
    }

    pub fn reply(&self, outcome: Outcome, microfuel: u64) -> Reply {
        Reply {
            host: self.host.clone(),
            id: self.id.clone(),
            revision: self.revision,
            request_id: self.request_id.clone(),
            microfuel,
            outcome,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub host: String,
    pub id: String,
    pub revision: u64,
    pub request_id: String,
    pub microfuel: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Proposal {
        proposal_id: String,
        status: MissionStatus,
        schedule: Schedule,
        changes: Vec<Change>,
    },
    Applied {
        new_revision: u64,
    },
    Stale,
    Unavailable,
    Unsure,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub kind: Kind,
    pub time_zone: String,
    pub next_at_secs: Option<u64>,
    pub runs: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Manual,
    At,
    Interval,
    Event,
}

impl Schedule {
    pub fn for_mission(m: &Mission) -> Option<Self> {
        if m.status == MissionStatus::Ended
            || m.pending_wake
            || m.active_run_id.is_some()
            || m.pending_event.is_some()
            || m.next_work_class.is_some()
            || m.brief.spare_capacity.is_some()
        {
            return None;
        }
        let (kind, next_at_secs) = match &m.brief.wake {
            MissionWake::At { at_secs } => (Kind::At, Some(*at_secs)),
            MissionWake::Interval { next_at_secs, .. } => (Kind::Interval, Some(*next_at_secs)),
            MissionWake::Event { .. } => (Kind::Event, None),
            MissionWake::Manual => (Kind::Manual, None),
            MissionWake::Question { .. } => return None,
        };
        Some(Self {
            kind,
            time_zone: "UTC".into(),
            next_at_secs,
            runs: m.status == MissionStatus::Active && next_at_secs.is_some(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    Instructions,
    DailyMicrofuel,
    IntervalSecs,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub field: Field,
    pub before: String,
    pub after: String,
}

impl std::fmt::Debug for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Change")
            .field("field", &self.field)
            .finish_non_exhaustive()
    }
}

impl Field {
    pub fn current(self, m: &Mission) -> Option<String> {
        match self {
            Self::Title => Some(m.brief.title.clone()),
            Self::Instructions => Some(m.brief.instructions.clone()),
            Self::DailyMicrofuel if m.funding_pool.is_none() => {
                Some(m.brief.daily_microfuel.to_string())
            }
            Self::IntervalSecs => match m.brief.wake {
                MissionWake::Interval { every_secs, .. } => Some(every_secs.to_string()),
                _ => None,
            },
            _ => None,
        }
    }

    fn valid(self, s: &str) -> bool {
        let number = || s.parse::<u64>().ok().filter(|n| n.to_string() == s);
        match self {
            Self::Title => text(s, 1024, false),
            Self::Instructions => text(s, MAX_PROMPT_BYTES, true),
            Self::DailyMicrofuel => number().is_some_and(|n| n <= (1 << 52)),
            Self::IntervalSecs => number().is_some_and(|n| n > 0 && n <= i64::MAX as u64),
        }
    }
}

impl Reply {
    pub fn valid_for(&self, request: &Request) -> bool {
        if !request.valid()
            || self.host != request.host
            || self.id != request.id
            || self.revision != request.revision
            || self.request_id != request.request_id
        {
            return false;
        }
        match &self.outcome {
            Outcome::Applied { new_revision } => {
                matches!(request.action, Action::Apply { .. })
                    && *new_revision == self.revision + 1
                    && (1..=MAX_MICROFUEL).contains(&self.microfuel)
            }
            Outcome::Proposal {
                proposal_id,
                status,
                schedule,
                changes,
            } => {
                matches!(request.action, Action::Preview { .. })
                    && token(proposal_id)
                    && (1..=MAX_MICROFUEL).contains(&self.microfuel)
                    && *status != MissionStatus::Ended
                    && schedule.time_zone == "UTC"
                    && schedule.next_at_secs.is_some()
                        == matches!(schedule.kind, Kind::At | Kind::Interval)
                    && schedule.runs
                        == (*status == MissionStatus::Active && schedule.next_at_secs.is_some())
                    && valid_changes(schedule, changes)
            }
            Outcome::Unavailable | Outcome::Stale | Outcome::Unsure => true,
        }
    }

    /// Apply just the fields displayed by both clients. A cadence change
    /// preserves the exact first timestamp and the Mission's paused state.
    pub fn reviewed_brief(&self, m: &Mission) -> Option<MissionBrief> {
        let Outcome::Proposal {
            status,
            schedule,
            changes,
            ..
        } = &self.outcome
        else {
            return None;
        };
        if m.revision != self.revision
            || m.id != self.id
            || m.host != self.host
            || m.status != *status
            || Schedule::for_mission(m).as_ref() != Some(schedule)
            || !(1..=MAX_MICROFUEL).contains(&self.microfuel)
            || !valid_changes(schedule, changes)
        {
            return None;
        }
        let mut next = m.brief.clone();
        for c in changes {
            if c.before != c.field.current(m)? {
                return None;
            }
            match c.field {
                Field::Title => next.title = c.after.clone(),
                Field::Instructions => next.instructions = c.after.clone(),
                Field::DailyMicrofuel => next.daily_microfuel = c.after.parse().ok()?,
                Field::IntervalSecs => {
                    let MissionWake::Interval { every_secs, .. } = &mut next.wake else {
                        return None;
                    };
                    *every_secs = c.after.parse().ok()?;
                }
            }
        }
        Some(next)
    }
}

fn valid_changes(schedule: &Schedule, changes: &[Change]) -> bool {
    (1..=4).contains(&changes.len())
        && changes.iter().enumerate().all(|(i, c)| {
            !changes[..i].iter().any(|other| other.field == c.field)
                && c.before != c.after
                && c.field.valid(&c.before)
                && c.field.valid(&c.after)
                && (c.field != Field::IntervalSecs || schedule.kind == Kind::Interval)
        })
}

#[cfg(test)]
mod tests;
