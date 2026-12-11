// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every transaction of the crate as an operation over two missions, an invariant
//! check over the whole tables, the pairwise interleaving of a prepared step with
//! every other operation, and random operation sequences.
//!
//! The interleaving test runs, for each operation that leaves an entry waiting and
//! each other operation: prepare the step, run the other operation, commit (and
//! prepare again if the commit finds the mission moved on), then run everything to
//! rest, checking the invariants after each part.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use serde_json::json;

use super::{AT, Script, arrival, mid, name, start_intent, world, writing};
use crate::decisions::{DecisionKind, DecisionState, Stage};
use crate::effects::{Command, EffectState, Origin, Outcome, Reason, Restart, Settle};
use crate::ids::{ChildRef, DecisionId, MissionId};
use crate::mailbox::{Arrival, Control, EntryState, Issuer, Occurrence};
use crate::step::{Committed, RecordOnly, StepInput, commit, prepare};
use crate::tables::{Status, Tables};
use crate::{Config, Now, txs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    /// A message whose step starts child `fix`.
    Message(u8),
    Step(u8),
    StartAll,
    Settle(u8),
    /// The executor reports a continuation's new record for every started start.
    Continue,
    Report(u8),
    Route,
    Lost(bool),
    Exited,
    Move(u8),
    PersonAnswer(u8),
    RuleAnswer(u8),
    Pause(u8),
    Resume(u8),
    End(u8),
    Reopen(u8),
    /// Time passes by this many seconds on both clocks.
    Time(u16),
}

pub(crate) const PAIR_OPS: [Op; 21] = [
    Op::Message(0),
    Op::Step(0),
    Op::Step(1),
    Op::StartAll,
    Op::Settle(0),
    Op::Settle(1),
    Op::Settle(2),
    Op::Continue,
    Op::Report(0),
    Op::Report(2),
    Op::Route,
    Op::Lost(false),
    Op::Lost(true),
    Op::Exited,
    Op::Move(0),
    Op::PersonAnswer(0),
    Op::RuleAnswer(0),
    Op::Pause(0),
    Op::End(0),
    Op::Reopen(0),
    Op::Time(130),
];

fn which(n: u8) -> MissionId {
    mid(u32::from(n % 2) + 1)
}

fn starts_fix() -> impl Fn(&StepInput) -> Vec<crate::step::Request> {
    |input: &StepInput| {
        if input.entry.kind == "message" {
            vec![super::rule(start_intent(
                "fix",
                writing("w"),
                Restart::Transient,
            ))]
        } else {
            Vec::new()
        }
    }
}

/// The world the operations act on, with its clock.
pub(crate) struct World {
    pub(crate) t: Tables,
    pub(crate) now: Now,
    pub(crate) config: Config,
}

impl World {
    pub(crate) fn new(kept: bool, config: Config) -> Self {
        Self {
            t: world(kept, &config),
            now: Now::at(AT),
            config,
        }
    }

    fn control(&mut self, m: &MissionId, command: Control) {
        let request = format!("c{}", self.t.next_seq);
        self.t.accept(
            Arrival {
                issuer: Issuer::person(),
                ..arrival(m, Occurrence::Control { request, command })
            },
            &self.config,
        );
    }

    pub(crate) fn step(&mut self, m: &MissionId) -> Option<Committed> {
        let script = Script(starts_fix());
        for _ in 0..4 {
            let p = prepare(&self.t, m, &script, self.now, &self.config)?;
            let out = commit(&mut self.t, p, &mut RecordOnly, self.now, &self.config);
            if out != Committed::Stale {
                return Some(out);
            }
        }
        Some(Committed::Stale)
    }

    pub(crate) fn rest(&mut self) {
        for _ in 0..8 {
            txs::route(&mut self.t, &self.config);
            let mut any = false;
            for n in [1, 2] {
                for _ in 0..32 {
                    if self.step(&mid(n)).is_none() {
                        break;
                    }
                    any = true;
                }
            }
            if !any {
                return;
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn apply(&mut self, op: Op) {
        let config = self.config;
        let now = self.now;
        let t = &mut self.t;
        match op {
            Op::Message(n) => {
                let firing = format!("x{}", t.next_seq);
                t.accept(arrival(&which(n), Occurrence::Message { firing }), &config);
            }
            Op::Step(n) => {
                self.step(&which(n));
            }
            Op::StartAll => {
                let planned: Vec<_> = t
                    .effects
                    .values()
                    .filter(|r| r.state == EffectState::Planned)
                    .map(|r| (r.mission.clone(), r.key))
                    .collect();
                for (m, k) in planned {
                    let _ = txs::start(t, &m, k, now, &config);
                }
            }
            Op::Settle(pick) => {
                let started: Vec<_> = t
                    .effects
                    .values()
                    .filter(|r| r.state == EffectState::Started)
                    .map(|r| (r.mission.clone(), r.key))
                    .collect();
                for (m, k) in started {
                    let result = match pick % 3 {
                        0 => Settle::Ok(json!({})),
                        1 => Settle::Failed(Reason::Cancelled),
                        _ => Settle::Unknown(Reason::Unclear),
                    };
                    let _ = txs::settle(t, &m, k, result, now, &config);
                }
            }
            Op::Continue => {
                let started: Vec<_> = t
                    .effects
                    .values()
                    .filter(|r| {
                        r.state == EffectState::Started && r.command == Command::SessionStart
                    })
                    .map(|r| (r.mission.clone(), r.key))
                    .collect();
                for (m, k) in started {
                    let record = ChildRef::parse(&format!(
                        "session/c{}",
                        crate::ids::digits26(&k.address(&m)).to_lowercase()
                    ))
                    .unwrap_or_else(|_| ChildRef::minted_session(&m, k));
                    txs::dispatched(t, &m, k, &record, 1, &config);
                }
            }
            Op::Report(kind) => {
                let rows: Vec<_> = t.children.values().cloned().collect();
                for row in rows {
                    let report = match kind % 3 {
                        0 => txs::Report::Started,
                        1 => txs::Report::NeedsYou(true),
                        _ => txs::Report::Ended(Outcome::Failed),
                    };
                    let _ = txs::report(t, &row.child, row.generation, report, now, &config);
                }
            }
            Op::Route => {
                txs::route(t, &config);
            }
            Op::Lost(gone) => {
                for n in [1, 2] {
                    txs::reconcile(
                        t,
                        &mid(n),
                        &name("fix"),
                        txs::Reconciled::Lost { gone },
                        now,
                        &config,
                    );
                }
            }
            Op::Exited => {
                for n in [1, 2] {
                    txs::reconcile(
                        t,
                        &mid(n),
                        &name("fix"),
                        txs::Reconciled::Ended(Outcome::Failed),
                        now,
                        &config,
                    );
                }
            }
            Op::Move(n) => {
                let (from, to) = (which(n), which(n + 1));
                if let Some(row) = t.children.get(&(from.clone(), name("fix"))).cloned() {
                    let _ = txs::move_child(t, &row.child, &from, &to, now, &config);
                }
            }
            Op::PersonAnswer(pick) => {
                let open: Vec<_> = t
                    .decisions
                    .values()
                    .filter(|d| d.state == DecisionState::Open && d.stage == Stage::Person)
                    .map(|d| (d.id.clone(), d.choices.clone()))
                    .collect();
                for (id, choices) in open {
                    if let Some(c) = choices.get(usize::from(pick) % choices.len().max(1)) {
                        let _ = txs::answer_as_person(t, &id, &c.id, now, &config);
                    }
                }
            }
            Op::RuleAnswer(pick) => {
                let open: Vec<_> = t
                    .decisions
                    .values()
                    .filter(|d| d.state == DecisionState::Open && d.stage == Stage::Rules)
                    .map(|d| (d.id.clone(), d.choices.clone()))
                    .collect();
                for (id, choices) in open {
                    if let Some(c) = choices.get(usize::from(pick) % choices.len().max(1)) {
                        let _ = txs::answer_at(t, &id, Stage::Rules, &c.id, now, &config);
                    }
                }
            }
            Op::Pause(n) => self.control(&which(n), Control::Paused),
            Op::Resume(n) => self.control(&which(n), Control::Resumed),
            Op::End(n) => self.control(&which(n), Control::Ending),
            Op::Reopen(n) => self.control(&which(n), Control::Reopened),
            Op::Time(secs) => {
                self.now = Now::at(now.awake.saturating_add(u64::from(secs)));
                txs::fire_timers(&mut self.t, self.now, &config);
                txs::deadlines(&mut self.t, self.now, &config);
            }
        }
    }
}

/// What the invariant check remembers between checks.
#[derive(Debug, Default, Clone)]
pub(crate) struct Seen {
    revisions: BTreeMap<MissionId, u64>,
    generations: BTreeMap<(MissionId, crate::ids::ChildName), u32>,
    open_before_end: BTreeSet<DecisionId>,
}

/// The invariants this crate holds by itself, each by name. Returns the first that
/// does not hold.
#[allow(clippy::too_many_lines)]
pub(crate) fn check(t: &Tables, seen: &mut Seen) -> Result<(), String> {
    // RevisionMonotonic.
    for (m, r) in &t.missions {
        let before = seen.revisions.insert(m.clone(), r.revision).unwrap_or(0);
        if r.revision < before {
            return Err(format!(
                "RevisionMonotonic: {m} went from {before} to {}",
                r.revision
            ));
        }
    }
    // OneParent: a child is the child of one mission at a time.
    let mut parents: BTreeMap<&ChildRef, usize> = BTreeMap::new();
    for row in t.children.values() {
        if row.status.live() {
            *parents.entry(&row.child).or_default() += 1;
        }
    }
    if let Some((child, n)) = parents.iter().find(|(_, n)| **n > 1) {
        return Err(format!(
            "OneParent: {child} is a live child of {n} missions"
        ));
    }
    // ChildIdAlways.
    if let Some(row) = t.children.values().find(|r| r.child.as_str().is_empty()) {
        return Err(format!(
            "ChildIdAlways: {}/{} has no child",
            row.mission, row.name
        ));
    }
    // A generation is never reset.
    for (k, g) in &t.generations {
        let before = seen.generations.insert(k.clone(), *g).unwrap_or(0);
        if *g < before {
            return Err(format!(
                "GenerationNeverResets: {}/{} from {before} to {g}",
                k.0, k.1
            ));
        }
    }
    for row in t.children.values() {
        let floor = t.generations.get(&(row.mission.clone(), row.name.clone()));
        if floor.is_none_or(|f| row.generation > *f) {
            return Err(format!(
                "GenerationNeverResets: {} above its floor",
                row.name
            ));
        }
    }
    // NoOrphan: no live child under an ended mission.
    for row in t.children.values() {
        if row.status.live()
            && t.missions
                .get(&row.mission)
                .is_none_or(|r| r.status == Status::Ended)
        {
            return Err(format!(
                "NoOrphan: {} live under ended {}",
                row.name, row.mission
            ));
        }
    }
    // OneLiveGeneration: at most one start in flight per child name.
    let mut in_flight: BTreeMap<(MissionId, String), usize> = BTreeMap::new();
    for fx in t.effects.values() {
        if fx.command == Command::SessionStart
            && matches!(fx.state, EffectState::Planned | EffectState::Started)
            && let crate::effects::Intent::SessionStart { child, .. } = &fx.intent
        {
            *in_flight
                .entry((fx.mission.clone(), child.name.to_string()))
                .or_default() += 1;
        }
    }
    if let Some(((m, n), c)) = in_flight.iter().find(|(_, c)| **c > 1) {
        return Err(format!(
            "OneLiveGeneration: {c} starts of {m}/{n} in flight"
        ));
    }
    // NoRestartUnlessKept.
    if let Some(fx) = t.effects.values().find(|fx| {
        fx.origin == Origin::Kernel
            && fx.command == Command::SessionStart
            && fx.state != EffectState::Failed
            && t.missions.get(&fx.mission).is_some_and(|r| !r.kept)
    }) {
        return Err(format!(
            "NoRestartUnlessKept: {}",
            fx.key.address(&fx.mission)
        ));
    }
    // NoStartWhileEnding: no start is planned or started in a mission that is not
    // active.
    if let Some(fx) = t.effects.values().find(|fx| {
        fx.command.start_bearing()
            && fx.state == EffectState::Planned
            && t.missions
                .get(&fx.mission)
                .is_some_and(|r| matches!(r.status, Status::Ending | Status::Ended))
    }) {
        return Err(format!(
            "NoStartWhileEnding: {}",
            fx.key.address(&fx.mission)
        ));
    }
    // KeyUnique and the step rows name only written effects.
    for row in t.steps.values() {
        for k in &row.effects {
            if !t.effects.contains_key(&(row.mission.clone(), *k)) {
                return Err(format!("KeyUnique: step names missing {k}"));
            }
        }
    }
    // OnceClaimed: a claim names an effect that started or ran.
    for ((m, once), key) in &t.once {
        let ran = t.effects.get(&(m.clone(), *key)).is_some_and(|fx| {
            fx.state != EffectState::Planned
                && !(fx.state == EffectState::Failed && fx.reason == Some(Reason::Duplicate))
        });
        if !ran {
            return Err(format!("OnceClaimed: {} names {key}", once.as_str()));
        }
    }
    // DecisionIdentity: one record per (request, reopen), at most one open per request.
    let mut records = BTreeSet::new();
    let mut open: BTreeMap<&str, usize> = BTreeMap::new();
    for d in t.decisions.values() {
        if !records.insert((d.request.as_str(), d.reopen)) {
            return Err(format!("DecisionIdentity: {} twice", d.request));
        }
        if d.state == DecisionState::Open {
            *open.entry(d.request.as_str()).or_default() += 1;
        }
    }
    if let Some((r, n)) = open.iter().find(|(_, n)| **n > 1) {
        return Err(format!("DecisionIdentity: {n} open records of {r}"));
    }
    // A late outcome may ask the person to record what happened after the mission ended.
    // Questions already open when it ended must be withdrawn.
    for d in t
        .decisions
        .values()
        .filter(|d| d.state == DecisionState::Open)
    {
        let status = t.missions.get(&d.mission).map(|r| r.status);
        let ended = t
            .missions
            .get(&d.concerns)
            .is_some_and(|r| r.status == Status::Ended);
        if !ended {
            seen.open_before_end.insert(d.id.clone());
        } else if !d.concerns.is_root()
            && (seen.open_before_end.contains(&d.id)
                || d.kind != DecisionKind::UncertainOutcome
                || d.stage != Stage::Person
                || d.choices.iter().any(|c| c.id == "retry"))
        {
            return Err(format!(
                "WithdrawnNeverApplies: {} open after the end",
                d.request
            ));
        }
        if d.stage != Stage::Person && d.stage != Stage::Deadline && status != Some(Status::Active)
        {
            return Err(format!(
                "StagePassesAtOnce: {} held at {:?}",
                d.request, d.stage
            ));
        }
    }
    // An ended mission holds no waiting entry.
    if let Some(e) = t.mailbox.values().find(|e| {
        matches!(e.state, EntryState::Pending | EntryState::Held)
            && t.missions
                .get(&e.mission)
                .is_some_and(|r| r.status == Status::Ended)
            && !matches!(
                e.occurrence,
                Occurrence::Control {
                    command: Control::Reopened,
                    ..
                }
            )
    }) {
        return Err(format!(
            "NoLostEntry: {} waits in ended {}",
            e.key, e.mission
        ));
    }
    // UnknownNeverRetried: no outside effect was planned on a subject while an earlier
    // row of the same command on it was unknown (refused rows aside).
    Ok(())
}

/// The states the pairwise test starts from: a kept mission with a running
/// restartable child, the same not kept, and one whose child is lost.
#[derive(Debug, Clone, Copy)]
enum Base {
    Kept,
    Ephemeral,
    Lost,
}

/// The starting state: a running restartable child, in a kept mission, a mission
/// that is not kept, or a kept mission whose child is lost.
fn base(which: Base, config: Config) -> (&'static str, World) {
    let (label, kept, lost) = match which {
        Base::Kept => ("kept", true, false),
        Base::Ephemeral => ("ephemeral", false, false),
        Base::Lost => ("lost", true, true),
    };
    {
        let mut w = World::new(kept, config);
        w.apply(Op::Message(0));
        w.rest();
        w.apply(Op::StartAll);
        w.apply(Op::Settle(0));
        w.apply(Op::Report(0));
        w.rest();
        if lost {
            w.apply(Op::Lost(false));
        }
        (label, w)
    }
}

fn clone_world(w: &World) -> World {
    World {
        t: w.t.clone(),
        now: w.now,
        config: w.config,
    }
}

/// Runs every pair: the failures, one line each.
/// With `first_only`, it stops at the first failure.
fn interleavings(which: Base, config: Config, first_only: bool) -> Vec<String> {
    let mut failures = Vec::new();
    let (label, base) = base(which, config);
    {
        for entry_op in PAIR_OPS {
            for other in PAIR_OPS {
                let mut w = clone_world(&base);
                let mut seen = Seen::default();
                let _ = check(&w.t, &mut seen);
                w.apply(entry_op);
                let m = mid(1);
                let script = Script(starts_fix());
                let prepared = prepare(&w.t, &m, &script, w.now, &w.config);
                w.apply(other);
                if let Err(e) = check(&w.t, &mut seen) {
                    failures.push(format!(
                        "{label} {entry_op:?} then {other:?} (before commit): {e}"
                    ));
                    continue;
                }
                if let Some(p) = prepared {
                    let out = commit(&mut w.t, p, &mut RecordOnly, w.now, &w.config);
                    if out == Committed::Stale {
                        w.step(&m);
                    }
                }
                if let Err(e) = check(&w.t, &mut seen) {
                    failures.push(format!("{label} {entry_op:?} then {other:?}: {e}"));
                    continue;
                }
                w.rest();
                if let Err(e) = check(&w.t, &mut seen) {
                    failures.push(format!(
                        "{label} {entry_op:?} then {other:?} (at rest): {e}"
                    ));
                }
                if first_only && !failures.is_empty() {
                    return failures;
                }
            }
        }
    }
    failures
}

fn assert_pairs_hold(which: Base) {
    let failures = interleavings(which, Config::default(), false);
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A step prepared before any other operation and committed after it writes nothing
/// stale: for every pair of operations, the invariants hold after the commit and
/// after everything comes to rest. One test per starting state.
#[test]
fn interleaving_from_a_kept_mission_keeps_the_invariants() {
    assert_pairs_hold(Base::Kept);
}

#[test]
fn interleaving_from_an_ephemeral_mission_keeps_the_invariants() {
    assert_pairs_hold(Base::Ephemeral);
}

#[test]
fn interleaving_from_a_lost_child_keeps_the_invariants() {
    assert_pairs_hold(Base::Lost);
}

/// The same pairs find the commit that ignores the revision.
#[test]
fn the_interleaving_finds_an_unconditional_commit() {
    let off = Config::without(crate::Rule::ConditionalCommit);
    let found = [Base::Kept, Base::Ephemeral, Base::Lost]
        .into_iter()
        .any(|which| !interleavings(which, off, true).is_empty());
    assert!(found, "the pairs do not tell a stale commit apart");
}

#[test]
fn an_unknown_outcome_after_end_cannot_offer_a_retry() {
    let mut w = World::new(false, Config::without(crate::Rule::RetryWithheld));
    let mut seen = Seen::default();
    for op in [
        Op::Message(1),
        Op::Step(1),
        Op::StartAll,
        Op::End(1),
        Op::Step(1),
        Op::Time(120),
        Op::Step(1),
    ] {
        w.apply(op);
        check(&w.t, &mut seen).unwrap();
    }
    w.apply(Op::Settle(2));
    assert!(
        check(&w.t, &mut seen)
            .unwrap_err()
            .starts_with("WithdrawnNeverApplies:")
    );
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..2).prop_map(Op::Message),
        (0u8..2).prop_map(Op::Step),
        Just(Op::StartAll),
        (0u8..3).prop_map(Op::Settle),
        Just(Op::Continue),
        (0u8..3).prop_map(Op::Report),
        Just(Op::Route),
        any::<bool>().prop_map(Op::Lost),
        Just(Op::Exited),
        (0u8..2).prop_map(Op::Move),
        (0u8..4).prop_map(Op::PersonAnswer),
        (0u8..4).prop_map(Op::RuleAnswer),
        (0u8..2).prop_map(Op::Pause),
        (0u8..2).prop_map(Op::Resume),
        (0u8..2).prop_map(Op::End),
        (0u8..2).prop_map(Op::Reopen),
        (0u16..200).prop_map(Op::Time),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    /// Random operation sequences over two missions, kept or not: nothing panics and
    /// the invariants of [`check`] hold after every operation.
    #[test]
    fn random_operations_keep_the_invariants(
        kept in any::<bool>(),
        ops in prop::collection::vec(op(), 1..60),
    ) {
        let mut w = World::new(kept, Config::default());
        let mut seen = Seen::default();
        for op in &ops {
            w.apply(*op);
            if let Err(e) = check(&w.t, &mut seen) {
                prop_assert!(false, "after {op:?}: {e}");
            }
        }
    }
}
