// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local Field memory. The authenticated transport supplies the host and actor.
use serde::{Deserialize, Serialize};

/// A bounded identifier used in local Field grants and writes.
pub fn valid_key(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// An unversioned observation or claim identifier.
pub fn stable_reference(reference: &str) -> bool {
    reference
        .split_once('/')
        .is_some_and(|(kind, id)| matches!(kind, "claim" | "observation") && valid_key(id))
}

/// A canonical positive revision of an observation or claim.
pub fn exact_reference(reference: &str) -> Option<(&str, u32)> {
    let (name, suffix) = reference.split_once("#r")?;
    let rev: u32 = suffix.parse().ok()?;
    (rev > 0 && stable_reference(name) && rev.to_string() == suffix).then_some((name, rev))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryGrant {
    pub project: String,
    pub run_id: String,
    pub scope: String,
    /// Exact Field observation or claim revision references the pass may read.
    pub readable: Vec<String>,
    /// Local Field quote selections reviewed for this pass.
    pub quotes: Vec<String>,
    pub allow_firsthand: bool,
    pub allow_claims: bool,
    pub max_writes: u16,
    pub expires_at: u64,
    pub retain_until: u64,
    /// Independent permission to deliver complete selected Field records to this pass.
    pub disclosure: Option<MemoryDisclosure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryDisclosure {
    pub purpose: String,
    /// Exact revisions, including supporting observations and original occurrences.
    pub records: Vec<String>,
    /// Exact locally saved quote IDs whose source information may be disclosed.
    pub quotes: Vec<String>,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemorySource {
    Firsthand,
    Quote { request_id: String },
    Observation { reference: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Supports,
    Challenges,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEdge {
    pub observation: String,
    pub relation: Relation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryBody {
    Observation {
        text: String,
        source: MemorySource,
    },
    Claim {
        proposition: String,
        statement: String,
        evidence: Vec<MemoryEdge>,
    },
    Withdraw {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryWrite {
    pub project: String,
    pub scope: String,
    pub operation_id: String,
    /// A stable observation/<id> or claim/<id>, without a revision.
    pub reference: String,
    pub expected_revision: u32,
    pub reported_at: Option<u64>,
    pub effective_at: Option<u64>,
    pub body: MemoryBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRead {
    pub project: String,
    pub reference: String,
    pub purpose: Option<String>,
    pub known_through: Option<u64>,
    pub effective_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryReceipt {
    pub reference: String,
    pub sequence: u64,
    pub recorded_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub receipt: MemoryReceipt,
    pub project: String,
    pub scope: String,
    pub actor: String,
    pub producing_pass: Option<String>,
    pub reported_at: Option<u64>,
    pub effective_at: Option<u64>,
    pub body: MemoryBody,
    /// Distinct authorized source occurrences. A repeated summary retains its original witness.
    pub witnesses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MemoryWriteResult {
    Saved { receipt: MemoryReceipt },
    Conflict { current: Option<String> },
    Unavailable,
}
