// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local requests shared between a session and a mission. The daemon supplies the actor.

use crate::verification::Requirement;
use serde::{Deserialize, Serialize};

pub const ROUTE: &str = "/v1/work";
pub const FOLLOWUPS: &str = "/v1/work/followups";
pub const COMPLETE: &str = "/v1/work/complete";
pub const MAX_FINAL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Session(String),
    Mission(String),
}

impl Subject {
    pub fn id(&self) -> &str {
        match self {
            Self::Session(id) | Self::Mission(id) => id,
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Session(id) => format!("session/{id}"),
            Self::Mission(id) => format!("mission/{id}"),
        }
    }
}

/// Only fingerprints cross the socket. The daemon checks both sides of the
/// exchange in the native conversation before closing its pane.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finish {
    pub asked: [u8; 32],
    pub digest: [u8; 32],
    pub observed_ms: u64,
    pub reviewed: bool,
}

/// Stays inside the wrapper. Never include the private reply in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Completion {
    pub request: String,
    pub reply: String,
    pub reviewed: bool,
}

/// Bounded excerpts from a verified reply. The wrapper supplies neither
/// a destination nor a command, edit, reviewer, or completion decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    /// Opaque per-message identity for refinements to a suggestion. Older
    /// wrappers and clients without a stable answer ID omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<[u8; 16]>,
    pub items: Vec<Followup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Followup {
    pub action: String,
    pub wait: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: u64,
    pub owner: Subject,
    pub title: String,
    /// The first unresolved condition. No commands or interactive content.
    pub status: String,
    /// Independent work, or where to look next.
    pub next: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A person may select either. Sessions act for themselves or their mission.
    pub owner: Option<Subject>,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    List,
    Find {
        key: String,
        folder: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
    },
    Stats {
        folder: String,
        days: u16,
    },
    Share {
        id: u64,
    },
    Show {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
    },
    Start {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Goal>,
        key: String,
        title: String,
        next: String,
    },
    Change {
        id: u64,
        revision: u64,
        edit: Edit,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Upgrade {
        change: UpgradeEdit,
    },
    Progress {
        next: String,
    },
    Wait {
        reason: String,
        next: String,
    },
    /// A commit and its independent reviewer. Optional landing URL for the watched checks.
    Target {
        head: String,
        reviewer: String,
        url: Option<String>,
    },
    Review {
        head: String,
        pass: bool,
        finding: String,
    },
    Rely {
        topic: String,
        number: u64,
    },
    Require {
        checks: Vec<String>,
    },
    Hold {
        reason: String,
    },
    Release,
    Transfer {
        to: Subject,
    },
    Pending {
        key: String,
        effect: String,
    },
    Resolve {
        key: String,
        receipt: String,
    },
    Finish {
        result: String,
    },
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub head: String,
    pub reviewer: String,
    pub author: String,
    pub url: Option<String>,
    pub review: Option<Review>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub pass: bool,
    pub finding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub topic: String,
    pub number: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    Reviewed,
    Checks,
    Merged,
}

impl Goal {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Reviewed => "Reviewed draft",
            Self::Checks => "Passing pull request checks",
            Self::Merged => "Confirmed merge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<Box<Upgrade>>,
    /// The result of a merge, distinct from the head that underwent review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Goal>,
    pub id: u64,
    pub key: String,
    pub revision: u64,
    pub created: u64,
    pub updated: u64,
    pub project: String,
    pub origin: Subject,
    pub owner: Subject,
    pub title: String,
    pub next: String,
    pub wait: Option<String>,
    pub hold: Option<String>,
    pub target: Option<Target>,
    pub dependencies: Vec<Dependency>,
    pub checks: Vec<Requirement>,
    /// Stable effect key and operation whose outcome is unknown.
    pub pending: Option<(String, String)>,
    pub result: Option<String>,
    pub cancelled: bool,
}

impl Record {
    pub fn open(&self) -> bool {
        self.result.is_none() && !self.cancelled
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery: Vec<String>,
    pub record: Record,
    pub card: Card,
    pub blockers: Vec<String>,
    pub history: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub at: u64,
    pub actor: String,
    pub revision: u64,
    pub edit: Edit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    pub days: u16,
    pub open: u64,
    pub oldest_seconds: u64,
    pub waiting_review: u64,
    pub pending: u64,
    pub finished: u64,
    pub cancelled: u64,
    pub changes_requested: u64,
    pub mean_finish_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<Flow>,
    pub items: Vec<Report>,
}

// A person selects a trusted runner independently of the proposal. No
// executable, script, path, credential, or server address crosses this API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradePlan {
    pub runner: String,
    pub from: String,
    pub to: String,
    pub image: String,
    pub plan: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    NeverStarted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum UpgradeEdit {
    Propose {
        plan: UpgradePlan,
    },
    Authorize {
        public_key: String,
    },
    Revoke,
    Claim {
        signature: String,
    },
    Receipt {
        outcome: Outcome,
        clone_id: String,
        signature: String,
    },
    Inconclusive {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradePhase {
    Proposed,
    Authorized,
    Claimed,
    Revoked,
    Settled(Outcome),
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upgrade {
    pub plan: UpgradePlan,
    pub proposer: String,
    pub owner: Subject,
    pub phase: UpgradePhase,
    /// [work.request] Once the person authorizes a run, further proposals
    /// retain the requirement for a passing receipt.
    #[serde(default)]
    pub required: bool,
    pub job: String,
    pub public_key: String,
    pub expires: u64,
    pub changed: u64,
    pub clone_id: String,
}
