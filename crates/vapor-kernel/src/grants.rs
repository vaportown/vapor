// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Grants: what a mission's rules, program, and manager may make Vapor do, and the
//! containment that keeps a child within its parent.
//!
//! Every pattern is a literal or a trailing-`*` prefix, so containment is decided by
//! string comparison. `contains` is a partial order over resolved grant sets (an
//! absent `harness`, `paths`, `fuel`, or `until` means "any"), and `meet` is the
//! largest set within both. `within_parent` is the check at save, start, and
//! adoption, where an absent field in the child means "what the parent allows".

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::decisions::DecisionKind;
use crate::{Config, Rule};

/// A literal, or a prefix ending in `*`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Pattern(pub String);

impl Pattern {
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(text.to_owned())
    }

    fn prefix(&self) -> Option<&str> {
        self.0.strip_suffix('*')
    }

    /// Whether this pattern matches the literal `name`.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self.prefix() {
            Some(prefix) => name.starts_with(prefix),
            None => self.0 == name,
        }
    }

    /// Whether every name this pattern matches, `other` matches too.
    #[must_use]
    pub fn within(&self, other: &Pattern) -> bool {
        match (self.prefix(), other.prefix()) {
            (_, Some(outer)) => self.0.starts_with(outer),
            (None, None) => self.0 == other.0,
            (Some(_), None) => false,
        }
    }

    /// The pattern that matches exactly what both match, when one is within the other.
    fn meet(&self, other: &Pattern) -> Option<Pattern> {
        if self.within(other) {
            Some(self.clone())
        } else if other.within(self) {
            Some(other.clone())
        } else {
            None
        }
    }
}

/// A record scope is hierarchical: `mission/self` covers `mission/self/child/fix`.
fn scope_within(inner: &Pattern, outer: &Pattern) -> bool {
    inner.within(outer)
        || (outer.prefix().is_none() && inner.0.starts_with(&format!("{}/", outer.0)))
}

fn scope_meet(a: &Pattern, b: &Pattern) -> Option<Pattern> {
    if scope_within(a, b) {
        Some(a.clone())
    } else if scope_within(b, a) {
        Some(b.clone())
    } else {
        None
    }
}

fn path_under(inner: &str, outer: &str) -> bool {
    inner == outer
        || (outer.ends_with('/') && inner.starts_with(outer))
        || inner.starts_with(&format!("{outer}/"))
}

/// One grant. Absent `harness`, `paths`, `fuel`, and `until` mean "any" once
/// resolved; absent `decide` and `events` mean none, at every level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub family: Vec<Pattern>,
    pub scope: Pattern,
    pub harness: Option<Vec<Pattern>>,
    pub paths: Option<Vec<String>>,
    pub fuel: Option<u64>,
    pub until: Option<u64>,
    pub decide: BTreeSet<DecisionKind>,
    pub events: Vec<Pattern>,
}

impl Grant {
    /// A grant of command families over the mission and its children, nothing else.
    #[must_use]
    pub fn families(id: &str, family: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            family: family.iter().map(|f| Pattern::new(f)).collect(),
            scope: Pattern::new("mission/self"),
            harness: None,
            paths: None,
            fuel: None,
            until: None,
            decide: BTreeSet::new(),
            events: Vec::new(),
        }
    }

    fn family_within(&self, outer: &Grant) -> bool {
        self.family
            .iter()
            .all(|p| outer.family.iter().any(|q| p.within(q)))
    }

    /// Whether `self` is covered by `outer`, both resolved.
    #[must_use]
    pub fn within(&self, outer: &Grant) -> bool {
        self.family_within(outer)
            && scope_within(&self.scope, &outer.scope)
            && opt_within(&self.harness, &outer.harness, |a, b| {
                a.iter().all(|p| b.iter().any(|q| p.within(q)))
            })
            && opt_within(&self.paths, &outer.paths, |a, b| {
                a.iter().all(|p| b.iter().any(|q| path_under(p, q)))
            })
            && opt_within(&self.fuel, &outer.fuel, |a, b| a <= b)
            && opt_within(&self.until, &outer.until, |a, b| a <= b)
            && self.decide.is_subset(&outer.decide)
            && self
                .events
                .iter()
                .all(|p| outer.events.iter().any(|q| scope_within(p, q)))
    }

    /// The check at save, start, and adoption: an absent field in `self` takes the
    /// parent grant's value, so only the fields `self` names are compared.
    #[must_use]
    pub fn within_parent(&self, parent: &Grant) -> bool {
        let mut resolved = self.clone();
        if resolved.harness.is_none() {
            resolved.harness.clone_from(&parent.harness);
        }
        if resolved.paths.is_none() {
            resolved.paths.clone_from(&parent.paths);
        }
        if resolved.fuel.is_none() {
            resolved.fuel = parent.fuel;
        }
        if resolved.until.is_none() {
            resolved.until = parent.until;
        }
        resolved.within(parent)
    }

    /// The largest grant within both, if any.
    #[must_use]
    pub fn meet(&self, other: &Grant) -> Option<Grant> {
        let family = meet_patterns(&self.family, &other.family, Pattern::meet);
        let scope = scope_meet(&self.scope, &other.scope)?;
        if family.is_empty() {
            return None;
        }
        Some(Grant {
            id: format!("{}&{}", self.id, other.id),
            family,
            scope,
            harness: opt_meet(&self.harness, &other.harness, |a, b| {
                meet_patterns(a, b, Pattern::meet)
            }),
            paths: opt_meet(&self.paths, &other.paths, |a, b| {
                let mut out = Vec::new();
                for p in a {
                    for q in b {
                        if path_under(p, q) {
                            out.push(p.clone());
                        } else if path_under(q, p) {
                            out.push(q.clone());
                        }
                    }
                }
                out.sort();
                out.dedup();
                out
            }),
            fuel: opt_meet(&self.fuel, &other.fuel, |a, b| *a.min(b)),
            until: opt_meet(&self.until, &other.until, |a, b| *a.min(b)),
            decide: self.decide.intersection(&other.decide).copied().collect(),
            events: meet_patterns(&self.events, &other.events, scope_meet),
        })
    }
}

fn opt_within<T>(inner: &Option<T>, outer: &Option<T>, f: impl Fn(&T, &T) -> bool) -> bool {
    match (inner, outer) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => f(a, b),
    }
}

fn opt_meet<T: Clone>(a: &Option<T>, b: &Option<T>, f: impl Fn(&T, &T) -> T) -> Option<T> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (Some(x), Some(y)) => Some(f(x, y)),
    }
}

fn meet_patterns(
    a: &[Pattern],
    b: &[Pattern],
    f: impl Fn(&Pattern, &Pattern) -> Option<Pattern>,
) -> Vec<Pattern> {
    let mut out: Vec<Pattern> = a
        .iter()
        .flat_map(|p| b.iter().filter_map(|q| f(p, q)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The most grants a held set may have. A meet down a chain of missions keeps only
/// grants that no other grant of the set covers, so the set does not grow as a
/// product; a start or save whose held set would be larger is refused (`grant`).
pub const MAX_GRANTS: usize = 32;

/// How many levels below root a child mission may sit. A `mission.start` that would
/// go deeper is refused (`grant`).
pub const MAX_NESTING: usize = 4;

/// A set of grants; it permits an act if one grant matches every field of the act.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantSet(pub Vec<Grant>);

/// What an effect asks of a grant set. Every field a grant can restrict is here, so
/// the check compares the whole grant, not its family and scope alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Act<'a> {
    /// `family.verb`, e.g. `session.start`.
    pub command: &'a str,
    /// The record it targets, e.g. `mission/self/child/fix`.
    pub target: &'a str,
    /// The harness a start runs (`claude:home`), when the effect names one.
    pub harness: Option<&'a str>,
    /// The folder a start works in, when the effect names one.
    pub path: Option<&'a str>,
    /// Calendar seconds now, for `until`.
    pub at: u64,
}

impl GrantSet {
    /// Everything: root's grants, which are the person's.
    #[must_use]
    pub fn everything(decide: BTreeSet<DecisionKind>) -> Self {
        let mut grant = Grant::families("root", &["*"]);
        grant.scope = Pattern::new("*");
        grant.decide = decide;
        grant.events = vec![Pattern::new("*")];
        Self(vec![grant])
    }

    /// `self ⊆ outer`: every grant of `self` is covered by one of `outer`.
    #[must_use]
    pub fn contained_in(&self, outer: &GrantSet) -> bool {
        self.0.iter().all(|g| outer.0.iter().any(|h| g.within(h)))
    }

    /// The check at save, start, and adoption, against the parent's held grants.
    #[must_use]
    pub fn within_parent(&self, parent: &GrantSet) -> bool {
        self.0
            .iter()
            .all(|g| parent.0.iter().any(|h| g.within_parent(h)))
    }

    /// The largest set within both, without grants another grant of it covers.
    #[must_use]
    pub fn meet(&self, other: &GrantSet) -> GrantSet {
        let all: Vec<Grant> = self
            .0
            .iter()
            .flat_map(|g| other.0.iter().filter_map(|h| g.meet(h)))
            .collect();
        let mut kept: Vec<Grant> = Vec::new();
        for (i, g) in all.iter().enumerate() {
            let covered = all
                .iter()
                .enumerate()
                .any(|(j, h)| j != i && g.within(h) && (!h.within(g) || j < i));
            if !covered {
                kept.push(g.clone());
            }
        }
        GrantSet(kept)
    }

    /// Whether the set is within [`MAX_GRANTS`].
    #[must_use]
    pub fn bounded(&self) -> bool {
        self.0.len() <= MAX_GRANTS
    }

    #[must_use]
    pub fn permits(&self, act: &Act<'_>) -> bool {
        self.0.iter().any(|g| {
            g.family.iter().any(|f| f.matches(act.command))
                && scope_within(&Pattern::new(act.target), &g.scope)
                && match (&g.harness, act.harness) {
                    (None, _) => true,
                    (Some(allowed), Some(h)) => allowed.iter().any(|p| p.matches(h)),
                    (Some(_), None) => false,
                }
                && match (&g.paths, act.path) {
                    (None, _) => true,
                    (Some(allowed), Some(p)) => allowed.iter().any(|q| path_under(p, q)),
                    (Some(_), None) => false,
                }
                && g.until.is_none_or(|until| act.at <= until)
                && g.fuel != Some(0)
        })
    }

    /// Whether the holder's rules, program, and manager may answer Decisions of `kind`.
    #[must_use]
    pub fn decides(&self, kind: DecisionKind) -> bool {
        self.0.iter().any(|g| g.decide.contains(&kind))
    }
}

/// The grants a mission holds: its pinned definition's grants met with its parent's.
#[must_use]
pub fn held(pinned: &GrantSet, parent_held: &GrantSet) -> GrantSet {
    pinned.meet(parent_held)
}

/// The grant part of the check on a self-change: the proposed version's grants
/// must be within what the mission holds now (its pinned version met with its
/// parent's), never within the newest stored version, which the person may have
/// written without moving the mission to it.
#[must_use]
pub fn self_change_within(
    proposed: &GrantSet,
    pinned: &GrantSet,
    parent_held: &GrantSet,
    head: &GrantSet,
    config: &Config,
) -> bool {
    if config.on(Rule::HeldGrants) {
        proposed.contained_in(&held(pinned, parent_held))
    } else {
        proposed.contained_in(head)
    }
}

/// Why a self-change that waited for the person is not applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyRefused {
    /// The mission's pin changed since the person was asked, and the change now
    /// widens beyond what the Decision listed.
    BaseChanged,
}

/// Applying a self-change the person answered `apply` checks it again against the
/// mission's pin at apply time: the person approved the widening the Decision listed,
/// not one that a later narrowing created.
pub fn apply_waiting_change(
    proposed: &GrantSet,
    listed_as_widening: bool,
    pinned_now: &GrantSet,
    parent_held: &GrantSet,
    config: &Config,
) -> Result<(), ApplyRefused> {
    if !config.on(Rule::RecheckOnApply) || listed_as_widening {
        return Ok(());
    }
    if proposed.contained_in(&held(pinned_now, parent_held)) {
        Ok(())
    } else {
        Err(ApplyRefused::BaseChanged)
    }
}
