// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] A route records the person's standing acceptance.
//! A stage describes work. Neither a stage nor a pull request closes a finding.

use super::*;

impl MissionRecord {
    /// Finishing a pass leaves a continuing mission active. A mission
    /// finishing under --until-done may already be preparing its result.
    pub fn active_for_handoff(&self) -> bool {
        self.status == Status::Active && !(self.done && self.auto_stop.is_some())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteAction {
    Preview,
    Accept,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub to: String,
    pub report_brief: u64,
    pub repair_brief: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Investigating,
    Reproduced,
    Fixing,
    Review,
    Merged,
    Verifying,
}

impl Stage {
    pub const ALL: [Self; 6] = [
        Self::Investigating,
        Self::Reproduced,
        Self::Fixing,
        Self::Review,
        Self::Merged,
        Self::Verifying,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Investigating => "investigating",
            Self::Reproduced => "reproduced",
            Self::Fixing => "fixing",
            Self::Review => "review",
            Self::Merged => "merged",
            Self::Verifying => "verifying",
        }
    }
}

/// A local observation can ask a manager to investigate. It confers no
/// permission to start workers, edit a brief, or change an owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Alert {
    ChangedBrief,
    Unavailable,
    Stopped,
    Collision,
    Full,
    MissingReceipt,
    StalledOwner,
    Conflict,
    ChecksFailed,
    ActionRequired,
    ReviewRequested,
    Ready,
    Stale,
    Closed,
    Merged,
    Untracked,
}

impl Alert {
    pub fn reason(self) -> &'static str {
        match self {
            Self::ChangedBrief => "Brief changed. Check the route.",
            Self::Unavailable => "Repair mission unavailable",
            Self::Stopped => "Repair mission stopped",
            Self::Collision => "The repair mission already uses this key",
            Self::Full => "The repair mission has no room for more findings",
            Self::StalledOwner => "Check the owner’s progress",
            Self::MissingReceipt => "Check the owner's acceptance",
            Self::Conflict => "Pull request has conflicts",
            Self::ChecksFailed => "Pull request checks failed",
            Self::ActionRequired => "Pull request needs action",
            Self::ReviewRequested => "Review requested on the pull request",
            Self::Ready => "Check review and merge permission",
            Self::Stale => "Pull request needs an update",
            Self::Closed => "Pull request closed without merging",
            Self::Merged => "Check the merged repair",
            Self::Untracked => "No local pull request update",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    /// Older reports have no known start time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Secs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_at: Option<Secs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_at: Option<Secs>,
    /// Bound repeated interruptions when a tracker alternates between states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_reviewed_at: Option<Secs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<Alert>,
    #[serde(default)]
    pub stalled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FollowUp {
    /// A literal prefix or "*". Only the person can authorize a route.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Route>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub progress: BTreeMap<String, Progress>,
}

impl FollowUp {
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty() && self.progress.is_empty()
    }
}

/// Counts only. A check-in never includes finding keys, URLs, or evidence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairTotals {
    pub unassigned: FindingTotals,
    pub open: FindingTotals,
    pub verified: FindingTotals,
    pub deferred: FindingTotals,
    pub needs_review: FindingTotals,
}
