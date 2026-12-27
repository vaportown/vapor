// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local requests shared between a session and a mission. The daemon supplies the actor.

use crate::verification::Requirement;
pub use crate::views::Subject;
use serde::{Deserialize, Serialize};

pub const ROUTE: &str = "/v1/work";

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
    Show {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
    },
    Start {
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
pub struct Record {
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
pub struct Reply {
    pub items: Vec<Report>,
}
