// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local enrollment, after-use invitations, and content-free judgments for Field evidence.
use serde::{Deserialize, Serialize};

pub fn opaque(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Enrollment {
    pub project: String,
    pub mode: Mode,
    /// Absolute Unix seconds. Off must have no deadline.
    pub until: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    Standard,
    Intensive,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub project: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    pub receipt_id: String,
    pub lookup_id: String,
    pub result_count: usize,
    /// Denominator of the uniform draw within this pass.
    pub eligible_in_pass: u8,
    pub order: super::field_evidence::EvidenceOrder,
    pub enrollment: Mode,
    pub expires_at: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub invitation: Option<Invitation>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub project: String,
    pub receipt_id: String,
    /// A skip explicitly declines the invitation. Without a response the grade stays unknown.
    pub response: Judgment,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Judgment {
    Skip,
    Grade {
        usefulness: Usefulness,
        rank: Option<u8>,
        evidence: Evidence,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Usefulness {
    Helpful,
    Irrelevant,
    Misleading,
    Missing,
    Unsure,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Supported,
    Partial,
    Unsupported,
    Unchecked,
}

impl Judgment {
    pub fn valid(&self) -> bool {
        match self {
            Self::Skip => true,
            Self::Grade { rank, evidence, .. } => match evidence {
                Evidence::Unchecked => rank.is_none(),
                _ => rank.is_some_and(|r| (1..=16).contains(&r)),
            },
        }
    }
}

/// Local person summary over one enrolled project, including interrupted passes.
#[derive(Default, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    pub version: u8,
    pub mode: Option<Mode>,
    pub until: Option<u64>,
    pub planned_pass_probability_per_100: u8,
    pub eligible_lookups: u32,
    pub eligible_passes: u32,
    pub unkeyed_passes: u32,
    pub incomplete_passes: u32,
    pub sampled: u32,
    pub invalidated_invitations: u32,
    pub without_recorded_offer: u32,
    pub helpful: u32,
    pub irrelevant: u32,
    pub misleading: u32,
    pub missing: u32,
    pub cap_excluded: u32,
    pub answered: u32,
    pub declined: u32,
    pub unsure: u32,
    pub unknown: u32,
    pub returned: u32,
    pub empty: u32,
    pub lookup_elapsed_ms: u64,
    pub capacity_excluded: bool,
    pub observer_failed: bool,
    /// These independent measures are unknown without attested evidence.
    pub cited: Option<u32>,
    pub task_outcomes: Option<u32>,
    pub grade_microfuel: Option<u64>,
}

/// Frozen v2 input for the existing offline scorer. The released format includes
/// these nullable independent outcome fields; this collector never infers them.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cohort {
    pub version: u8,
    pub seed: String,
    pub sample_size: usize,
    pub receipts: Vec<Receipt>,
    pub feedback: Vec<Graded>,
    pub declined_ids: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub id: String,
    pub pass_id: String,
    pub result_count: u32,
    pub latency_ms: u64,
    pub cited: Option<bool>,
    pub task_outcome: Option<Outcome>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Corrected,
    Failed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Graded {
    pub id: String,
    pub usefulness: Usefulness,
    pub rank: Option<u8>,
    pub evidence: Evidence,
}

impl Cohort {
    pub fn valid(&self) -> bool {
        self.version == 2
            && opaque(&self.seed)
            && self.receipts.len() <= 4096
            && self.sample_size <= self.receipts.len()
            && self.feedback.len() + self.declined_ids.len() <= self.sample_size
            && self.receipts.iter().all(|r| {
                opaque(&r.id)
                    && opaque(&r.pass_id)
                    && r.result_count <= 16
                    && r.latency_ms <= 86_400_000
                    && r.cited.is_none()
                    && r.task_outcome.is_none()
            })
            && self.feedback.iter().all(|f| {
                opaque(&f.id)
                    && match f.evidence {
                        Evidence::Unchecked => f.rank.is_none(),
                        _ => f.rank.is_some_and(|n| (1..=16).contains(&n)),
                    }
            })
            && self.declined_ids.iter().all(|id| opaque(id))
    }
}
