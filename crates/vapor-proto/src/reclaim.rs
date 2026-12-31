// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only the person can change cleanup settings. A preview changes nothing.

use serde::{Deserialize, Serialize};

pub const DEFAULT_DAYS: u16 = 7;
pub const MAX_DAYS: u16 = 365;
pub const HOUR: u64 = 3600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Preview {
        project: Project,
    },
    Apply {
        project: Project,
        plan: String,
    },
    Schedule {
        project: Project,
        plan: String,
        below_bytes: u64,
    },
    Status,
    Automatic {
        directory: Option<String>,
        paused: bool,
    },
    Pause {
        directory: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub directory: String,
    pub idle_days: u16,
    /// Cache plans never authorize removing a checkout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worktrees: bool,
}

impl Project {
    pub fn valid(&self) -> bool {
        self.directory.starts_with('/')
            && self.directory.len() <= 4096
            && !self.directory.chars().any(char::is_control)
            && (1..=MAX_DAYS).contains(&self.idle_days)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub project: Project,
    /// The exact cache names the person saw. An update cannot add another.
    pub caches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<Worktree>,
    pub below_bytes: u64,
    pub next_check_secs: u64,
    pub last: Option<Run>,
}

impl Schedule {
    /// A missing result is not permission to repeat a removal.
    pub fn suspended(&self) -> bool {
        self.last.as_ref().is_some_and(|run| {
            run.outcomes()
                .any(|outcome| matches!(outcome, Outcome::Removing | Outcome::Stopped))
        })
    }

    pub fn due(&self, now: u64) -> bool {
        self.next_check_secs <= now && !self.suspended()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Eligible,
    Skipped,
    Removing,
    Removed,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cache {
    pub relative: String,
    pub can_schedule: bool,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub estimated_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worktree {
    pub directory: String,
    pub branch: String,
    pub head: String,
    /// Binds the checkout to the reviewed files and Git registration.
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeResult {
    pub worktree: Worktree,
    pub can_schedule: bool,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub estimated_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
    pub project: Project,
    pub checked_at_secs: u64,
    pub available_bytes: Option<u64>,
    pub after_bytes: Option<u64>,
    pub caches: Vec<Cache>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<WorktreeResult>,
    pub reason: Option<String>,
}

impl Run {
    pub fn outcomes(&self) -> impl Iterator<Item = &Outcome> {
        self.caches
            .iter()
            .map(|c| &c.outcome)
            .chain(self.worktrees.iter().map(|w| &w.outcome))
    }
}

/// The daemon checks linked worktrees on this computer while Shepherd is on.
/// A stopped removal requires an explicit resume, including after restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Automatic {
    pub paused: bool,
    pub suspended: bool,
    pub excluded: std::collections::BTreeSet<String>,
    pub next_check_secs: u64,
}

impl Automatic {
    pub fn due(&self, now: u64) -> bool {
        !self.paused && !self.suspended && self.next_check_secs <= now
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Report {
    Preview {
        run: Run,
        plan: Option<String>,
    },
    Apply {
        run: Run,
    },
    Status {
        #[serde(default)]
        shepherd: bool,
        #[serde(default)]
        automatic: Automatic,
        schedules: Vec<Schedule>,
        last_apply: Option<Run>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        worktree_history: Vec<Run>,
    },
}
