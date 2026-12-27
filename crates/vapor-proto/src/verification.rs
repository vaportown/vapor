// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Project checks, their replay inputs, and the requirements a mission pins.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub id: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub version: u32,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    pub claim: String,
    pub tests: Vec<String>,
    pub files: Vec<String>,
    pub counterexample: String,
    pub control: String,
    pub runner: Runner,
    pub command: Vec<String>,
    pub cases: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Node,
    Rust,
}

/// A completed runner must account for the named cases in the project check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    Incomplete,
}

pub const ROUTE: &str = "/v1/field/checks";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub number: u64,
    pub worktree: String,
    pub revision: String,
    pub clean: bool,
    pub digest: String,
    pub decision: Option<u64>,
    pub author: Option<String>,
    pub started: u64,
    pub finished: Option<u64>,
    pub outcome: CheckOutcome,
    pub failed_case: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub folder: String,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Inspect {
        id: Option<String>,
        file: Option<String>,
        history: bool,
    },
    Begin {
        id: String,
        command: Vec<String>,
    },
    Finish {
        id: String,
        number: u64,
        outcome: CheckOutcome,
        failed_case: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    /// Fingerprint of the inspected directory. A diagnostic must match it
    /// without allocating an attempt on the shared board.
    #[serde(default)]
    pub worktree: String,
    pub revision: String,
    pub clean: bool,
    pub checks: Vec<Finding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub check: Check,
    pub digest: String,
    pub decision: Option<u64>,
    pub state: State,
    pub attempts: Vec<Attempt>,
    /// Present only on inspection, without names or paths of dependent work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_impact: Option<ReplayImpact>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayImpact {
    pub other_revision: bool,
    pub other_worktree: bool,
    pub missions: usize,
    pub requests: usize,
    pub in_session: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Missing,
    Stale,
    Incomplete,
    Failed,
    Advisory,
    Passed,
}
