// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read-only searches within explicit, exact Field revisions. No input can name a file or SQL.
use crate::field_memory::{
    MemoryBody, MemoryEntry, MemoryRead, MemoryWrite, Relation, exact_reference,
};
use serde::{Deserialize, Serialize};

pub const MAX_PINS: usize = 16;
pub const PAGE_PINS: usize = 2;
pub const MAX_PAGE_BYTES: usize = 32 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceLink {
    pub observation: String,
    pub relation: Option<Relation>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceSearch {
    pub project: String,
    pub pins: Vec<String>,
    pub text: Option<String>,
    pub links_to: Option<EvidenceLink>,
    pub purpose: Option<String>,
    pub known_through: Option<u64>,
    pub effective_at: Option<u64>,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidencePage {
    pub rows: Vec<MemoryEntry>,
    /// Position in the caller's own pin list. Independent of matches, their size or visibility.
    pub next_offset: Option<usize>,
}

/// A typed operation available to the person and to a Mission pass.
/// Grant management stays separate from the operations a pass can request.
pub enum MemoryAction {
    Read(MemoryRead),
    Write(MemoryWrite),
    Search(EvidenceSearch),
}

impl MemoryAction {
    /// Decode the source bytes directly, so a duplicate key cannot hide a selection.
    pub fn decode(operation: &str, bytes: &[u8]) -> Option<Self> {
        match operation {
            "search" => serde_json::from_slice(bytes)
                .ok()
                .filter(EvidenceSearch::valid)
                .map(Self::Search),
            "read" => serde_json::from_slice(bytes).ok().map(Self::Read),
            "write" => serde_json::from_slice(bytes).ok().map(Self::Write),
            _ => None,
        }
    }
}

/// This checks the identity and time fences in a host reply before printing its content.
pub fn matches_read(query: &MemoryRead, row: &MemoryEntry) -> bool {
    let Some((name, _)) = exact_reference(&row.receipt.reference) else {
        return false;
    };
    let kind = match &row.body {
        MemoryBody::Observation { .. } => name.starts_with("observation/"),
        MemoryBody::Claim { .. } => name.starts_with("claim/"),
        MemoryBody::Withdraw { .. } => true,
    };
    kind && row.project == query.project
        && (row.receipt.reference == query.reference || name == query.reference)
        && row.receipt.sequence > 0
        && query
            .known_through
            .is_none_or(|s| row.receipt.sequence <= s)
        && query
            .effective_at
            .is_none_or(|t| row.effective_at.is_some_and(|e| e <= t))
}

impl EvidenceSearch {
    pub fn valid(&self) -> bool {
        !self.project.trim().is_empty()
            && self.project != "*"
            && self.project.len() <= 1024
            && !self.project.chars().any(char::is_control)
            && self.purpose.as_ref().is_none_or(|p| {
                !p.trim().is_empty() && p.len() <= 256 && !p.chars().any(char::is_control)
            })
            && (1..=MAX_PINS).contains(&self.pins.len())
            && self.offset < self.pins.len()
            && self.offset.is_multiple_of(PAGE_PINS)
            && self
                .pins
                .iter()
                .enumerate()
                .all(|(i, p)| exact_reference(p).is_some() && !self.pins[..i].contains(p))
            && self.text.as_ref().is_none_or(|s| {
                !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
            })
            && self.links_to.as_ref().is_none_or(|link| {
                exact_reference(&link.observation)
                    .is_some_and(|(name, _)| name.starts_with("observation/"))
            })
    }

    pub fn next_offset(&self) -> Option<usize> {
        let next = self.offset.checked_add(PAGE_PINS)?;
        (next < self.pins.len()).then_some(next)
    }

    pub fn read(&self, pin: &str) -> MemoryRead {
        MemoryRead {
            project: self.project.clone(),
            reference: pin.to_owned(),
            purpose: self.purpose.clone(),
            known_through: self.known_through,
            effective_at: self.effective_at,
        }
    }

    pub fn matches(&self, row: &MemoryEntry) -> bool {
        if let Some(link) = &self.links_to {
            let MemoryBody::Claim { evidence, .. } = &row.body else {
                return false;
            };
            if !evidence.iter().any(|e| {
                e.observation == link.observation && link.relation.is_none_or(|r| e.relation == r)
            }) {
                return false;
            }
        }
        let Some(text) = &self.text else { return true };
        let needle = text.to_lowercase();
        let contains = |s: &str| s.to_lowercase().contains(&needle);
        match &row.body {
            MemoryBody::Observation { text, .. } => contains(text),
            MemoryBody::Claim {
                proposition,
                statement,
                ..
            } => contains(proposition) || contains(statement),
            MemoryBody::Withdraw { reason } => contains(reason),
        }
    }

    pub fn accepts(&self, page: &EvidencePage) -> bool {
        if !self.valid() || page.next_offset != self.next_offset() || page.rows.len() > PAGE_PINS {
            return false;
        }
        let mut pins = self.pins.iter().skip(self.offset).take(PAGE_PINS);
        page.rows.iter().all(|row| {
            pins.any(|pin| pin == &row.receipt.reference)
                && matches_read(&self.read(&row.receipt.reference), row)
                && self.matches(row)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_actions_require_one_complete_request_and_exclude_grants() {
        let read: &[u8] = br#"{"project":"books","reference":"claim/p#r1"}"#;
        assert!(matches!(
            MemoryAction::decode("read", read),
            Some(MemoryAction::Read(_))
        ));
        for op in ["grant", "revoke", "search", "write", "unknown"] {
            assert!(MemoryAction::decode(op, read).is_none());
        }
        assert!(MemoryAction::decode("read", &read[..read.len() - 1]).is_none());
        for suffix in [b"{}".as_slice(), b"\xff"] {
            assert!(MemoryAction::decode("read", &[read, suffix].concat()).is_none());
        }
    }

    #[test]
    fn bounded_pins_and_offsets_are_independent_of_matches() {
        let pins: Vec<_> = (0..MAX_PINS)
            .map(|i| format!("observation/row-{i}#r1"))
            .collect();
        let mut q = EvidenceSearch {
            project: "books".into(),
            pins,
            text: None,
            links_to: None,
            purpose: None,
            known_through: None,
            effective_at: None,
            offset: 0,
        };
        for offset in (0..MAX_PINS).step_by(PAGE_PINS) {
            q.offset = offset;
            assert!(q.valid());
            assert_eq!(
                q.next_offset(),
                (offset + PAGE_PINS < MAX_PINS).then_some(offset + PAGE_PINS)
            );
        }
        for offset in [1, MAX_PINS, usize::MAX] {
            q.offset = offset;
            assert!(!q.valid());
        }
        q.offset = 0;
        q.pins.push("claim/extra#r1".into());
        assert!(!q.valid());
        q.pins.pop();
        let first = q.pins[0].clone();
        q.pins[1] = first;
        assert!(!q.valid());
        q.pins = vec!["observation/a#r01".into()];
        assert!(!q.valid());
        q.pins = vec!["claim/a#r1".into()];
        q.links_to = Some(EvidenceLink {
            observation: "claim/b#r1".into(),
            relation: None,
        });
        assert!(!q.valid());
        q.links_to = None;
        q.text = Some("x".repeat(129));
        assert!(!q.valid());
        q.text = None;
        q.project = "*".into();
        assert!(!q.valid());
    }
}
