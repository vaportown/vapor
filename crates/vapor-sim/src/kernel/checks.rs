// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The invariants the kernel simulation checks after every transaction, each by
//! name. The first group restates the ones `docs/mission-actor.md` lists for the
//! crate's own tests; the rest need the outside world, crashes, two clocks, or the
//! step's view, which only the simulation has. Every check judges the rules as the
//! design states them, whatever rule a liar configuration turned off.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use vapor_kernel::decisions::{DecisionKind, DecisionState, Stage};
use vapor_kernel::effects::{
    Command, EffectRow, EffectState, Intent, Origin, Outcome, Reason, ResolvedBy, Restart,
    blocked_by_unknown,
};
use vapor_kernel::grants::GrantSet;
use vapor_kernel::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId};
use vapor_kernel::mailbox::{
    ChildChange, Control, DecisionEvent, Entry, EntryState, IssuerKind, Occurrence, Source,
};
use vapor_kernel::step::{Committed, StepInput, TIMER_LOST};
use vapor_kernel::tables::{
    ChildKind, ChildRow, ChildStatus, Clock, MissionRecord, Status, Tables, Timer,
};
use vapor_kernel::{Config, Now};

use super::{ReqState, Sim, Store, Tx, World};

/// Every invariant a run can report, by name.
pub const INVARIANTS: [&str; 44] = [
    "RevisionMonotonic",
    "OneParent",
    "ChildIdAlways",
    "GenerationNeverResets",
    "NoOrphan",
    "NoRestartUnlessKept",
    "NoStartWhileEnding",
    "KeyUnique",
    "OnceClaimed",
    "DecisionIdentity",
    "WithdrawnNeverApplies",
    "StagePassesAtOnce",
    "NoLostEntry",
    "OperationOnce",
    "IntentBeforeEffect",
    "FailedIsFinal",
    "UnknownPendingRefused",
    "StartRechecked",
    "UnknownStartStaysStarting",
    "OneLiveGeneration",
    "OneStartInFlight",
    "ExitAccounted",
    "NoPendingAfterEnd",
    "SupervisionAwake",
    "PersonOnlyChoices",
    "IssuerFromArrival",
    "DecisionFollowsMove",
    "FuelNeverNegative",
    "CommitConditional",
    "RestartBound",
    "RePrepareBound",
    "KeyStable",
    "EffectsSettled",
    "RootHoldsOnlyHanded",
    "UnansweredStagePasses",
    "ControlLaneFirst",
    "EveryReportDelivered",
    "LeftWhenRouted",
    "MoveFromNamedParent",
    "EphemeralEndsAtRest",
    "ExitReflected",
    "MoveCarriesEntries",
    "ChildTimersWithHolder",
    "RootRuleCommandsOnlyRoot",
];

type Found = Result<(), (&'static str, String)>;

fn bad<T>(invariant: &'static str, detail: String) -> Result<T, (&'static str, String)> {
    Err((invariant, detail))
}

/// Root's grants in the simulation: everything, and `decide` for outcomes and
/// questions.
#[must_use]
pub fn root_grants() -> GrantSet {
    GrantSet::everything(
        [DecisionKind::UncertainOutcome, DecisionKind::Question]
            .into_iter()
            .collect(),
    )
}

/// Every row a step of one mission reads, as it stood: the commit must find them
/// unchanged, or write nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadSet {
    record: Option<MissionRecord>,
    entry: Option<Entry>,
    entry_seq: u64,
    children: Vec<ChildRow>,
    generations: Vec<(ChildName, u32)>,
    effects: Vec<EffectRow>,
    decisions: Vec<vapor_kernel::decisions::Decision>,
    timers: Vec<(String, Timer)>,
    /// Fuel reserved for its sessions, and where its children's events go.
    reservations: Vec<(ChildRef, u64)>,
    stays: usize,
    now: Now,
}

impl ReadSet {
    #[must_use]
    pub fn of(t: &Tables, m: &MissionId, input: &StepInput) -> Self {
        let seq = t
            .keys
            .get(&(m.clone(), input.entry.key.clone()))
            .copied()
            .unwrap_or(0);
        Self::at(t, m, seq, Now::default())
    }

    pub(crate) fn at(t: &Tables, m: &MissionId, entry_seq: u64, now: Now) -> Self {
        Self {
            record: t.missions.get(m).cloned(),
            entry: t.mailbox.get(&entry_seq).cloned(),
            entry_seq,
            children: t
                .children
                .values()
                .filter(|r| &r.mission == m)
                .cloned()
                .collect(),
            generations: t
                .generations
                .iter()
                .filter(|((mm, _), _)| mm == m)
                .map(|((_, n), g)| (n.clone(), *g))
                .collect(),
            effects: t
                .effects
                .values()
                .filter(|r| &r.mission == m)
                .cloned()
                .collect(),
            decisions: t
                .decisions
                .values()
                .filter(|d| &d.concerns == m || &d.mission == m)
                .cloned()
                .collect(),
            timers: t
                .timers
                .iter()
                .filter(|((mm, _), _)| mm == m)
                .map(|((_, k), v)| (k.clone(), *v))
                .collect(),
            reservations: t
                .reservations
                .iter()
                .filter(|((mm, _), _)| mm == m)
                .map(|((_, c), v)| (c.clone(), *v))
                .collect(),
            stays: t.stays.iter().filter(|s| &s.mission == m).count(),
            now,
        }
    }

    pub(crate) fn now(&self) -> Now {
        self.now
    }

    pub(crate) fn with_now(mut self, now: Now) -> Self {
        self.now = now;
        self
    }

    #[must_use]
    pub fn entry_seq(&self) -> u64 {
        self.entry_seq
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.record.as_ref().map_or(0, |r| r.revision)
    }

    /// The first difference, by what differs.
    fn differs(&self, other: &Self) -> Option<&'static str> {
        if self.record != other.record {
            Some("the mission's row")
        } else if self.entry != other.entry {
            Some("the entry")
        } else if self.children != other.children || self.generations != other.generations {
            Some("its children")
        } else if self.effects != other.effects {
            Some("its effects")
        } else if self.decisions != other.decisions {
            Some("its Decisions")
        } else if self.timers != other.timers {
            Some("its timers")
        } else if self.reservations != other.reservations || self.stays != other.stays {
            Some("its session records")
        } else {
            None
        }
    }
}

/// What the checks remember between transactions.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    revisions: BTreeMap<MissionId, u64>,
    generations: BTreeMap<(MissionId, ChildName), u32>,
    /// Each timer by mission, key, and due time: the clock readings when it was set.
    timers: BTreeMap<(MissionId, String, u64), Now>,
    /// Decisions seen open while the mission they concern had not ended.
    open_before_end: BTreeSet<DecisionId>,
    /// Root's rows seen `handed`, by name.
    handed: BTreeSet<ChildName>,
    /// Mailbox sequences below this have been checked as new arrivals.
    arrivals_seen: u64,
    /// The child each kernel timer is about, by mission and key.
    timer_child: BTreeMap<(MissionId, String), ChildRef>,
}

impl Seen {
    /// A timer a move carried keeps the clock readings from when it was set.
    pub(crate) fn carry_timer(&mut self, from: &MissionId, to: &MissionId, key: &str, due: u64) {
        if let Some(set) = self
            .timers
            .get(&(from.clone(), key.to_owned(), due))
            .copied()
        {
            self.timers.insert((to.clone(), key.to_owned(), due), set);
        }
    }

    pub(crate) fn observe_timers(&mut self, t: &Tables, now: Now) {
        for ((m, k), timer) in &t.timers {
            self.timers
                .entry((m.clone(), k.clone(), timer.due))
                .or_insert(now);
        }
    }
}

/// A Decision's state, stage, and answer (choice and stage), as a snapshot holds it.
type DecisionView = (DecisionState, Stage, Option<(String, Stage)>);

/// The projection of the store and the world that the trace records and the
/// per-transaction checks compare.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Snapshot {
    missions: BTreeMap<MissionId, (u64, Status)>,
    fx: BTreeMap<(MissionId, EffectKey), (EffectState, Option<Reason>, Command)>,
    rows: BTreeMap<(MissionId, ChildName), (ChildRef, u32, ChildStatus)>,
    decisions: BTreeMap<DecisionId, DecisionView>,
    timers: BTreeMap<(MissionId, String), (u64, Clock)>,
    performed: BTreeMap<String, u32>,
    requests: BTreeMap<String, ReqState>,
    /// Entries about children that wait, by mission.
    child_pending: BTreeSet<(MissionId, u64)>,
}

impl Snapshot {
    pub(crate) fn of(store: &Store, world: &World) -> Self {
        let t = &store.t;
        Self {
            missions: t
                .missions
                .iter()
                .map(|(m, r)| (m.clone(), (r.revision, r.status)))
                .collect(),
            fx: t
                .effects
                .iter()
                .map(|(k, r)| (k.clone(), (r.state, r.reason.clone(), r.command)))
                .collect(),
            rows: t
                .children
                .iter()
                .map(|(k, r)| (k.clone(), (r.child.clone(), r.generation, r.status)))
                .collect(),
            decisions: t
                .decisions
                .iter()
                .map(|(id, d)| {
                    (
                        id.clone(),
                        (
                            d.state,
                            d.stage,
                            d.answer.as_ref().map(|a| (a.choice.clone(), a.stage)),
                        ),
                    )
                })
                .collect(),
            timers: t
                .timers
                .iter()
                .map(|(k, v)| (k.clone(), (v.due, v.clock)))
                .collect(),
            performed: world.performed.clone(),
            requests: store
                .requests
                .iter()
                .map(|(a, r)| (a.clone(), r.state))
                .collect(),
            child_pending: t
                .mailbox
                .values()
                .filter(|e| {
                    e.source == Source::Child
                        && matches!(e.state, EntryState::Pending | EntryState::Held)
                })
                .map(|e| (e.mission.clone(), e.seq))
                .collect(),
        }
    }

    /// What changed, as the trace records it.
    pub(crate) fn diff(&self, after: &Self) -> Value {
        let mut out = serde_json::Map::new();
        let missions: Vec<Value> = after
            .missions
            .iter()
            .filter(|(m, v)| self.missions.get(*m) != Some(*v))
            .map(|(m, (rev, st))| {
                let before = self.missions.get(m);
                json!({"m": m.as_str(), "rev": [before.map(|b| b.0), rev],
                    "status": [before.map(|b| b.1), st]})
            })
            .collect();
        let fx: Vec<Value> = after
            .fx
            .iter()
            .filter(|(k, v)| self.fx.get(*k) != Some(*v))
            .map(|((m, k), (st, reason, cmd))| {
                json!({"m": m.as_str(), "key": k.to_string(), "cmd": cmd,
                    "from": self.fx.get(&(m.clone(), *k)).map(|v| v.0), "to": st,
                    "reason": reason})
            })
            .collect();
        let rows: Vec<Value> = self
            .rows
            .keys()
            .chain(after.rows.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|k| self.rows.get(*k) != after.rows.get(*k))
            .map(|(m, n)| {
                let show = |v: Option<&(ChildRef, u32, ChildStatus)>| {
                    v.map(|(c, g, s)| json!({"child": c.as_str(), "gen": g, "status": s}))
                };
                json!({"m": m.as_str(), "name": n.as_str(),
                    "from": show(self.rows.get(&(m.clone(), n.clone()))),
                    "to": show(after.rows.get(&(m.clone(), n.clone())))})
            })
            .collect();
        let decisions: Vec<Value> = after
            .decisions
            .iter()
            .filter(|(k, v)| self.decisions.get(*k) != Some(*v))
            .map(|(id, (st, stage, answer))| {
                let before = self.decisions.get(id);
                json!({"id": id.as_str(), "from": before.map(|b| (b.0, b.1)),
                    "to": [st, stage], "answer": answer})
            })
            .collect();
        let performed: Vec<Value> = after
            .performed
            .iter()
            .filter(|(k, v)| self.performed.get(*k) != Some(*v))
            .map(|(a, n)| json!({"address": a, "count": n}))
            .collect();
        let requests: Vec<Value> = after
            .requests
            .iter()
            .filter(|(k, v)| self.requests.get(*k) != Some(*v))
            .map(|(a, s)| json!({"address": a, "from": self.requests.get(a), "to": s}))
            .collect();
        for (k, v) in [
            ("missions", missions),
            ("fx", fx),
            ("rows", rows),
            ("decisions", decisions),
            ("performed", performed),
            ("requests", requests),
        ] {
            if !v.is_empty() {
                out.insert(k.to_owned(), Value::Array(v));
            }
        }
        Value::Object(out)
    }
}

/// The checks after one transaction.
pub(crate) fn after_tx(sim: &mut Sim, tx: Tx, before: &Snapshot, after: &Snapshot) -> Found {
    tables(&sim.store.t, &mut sim.checks)?;
    starts_in_flight(sim)?;
    let now = sim.now;
    outside(sim, tx, before, after)?;
    timers(sim, tx, before, after, now)?;
    decisions(sim, tx, before, after)?;
    fuel(sim, before, after)?;
    moves(sim)?;
    if sim.store.lock.is_some() {
        return bad("RePrepareBound", "the lock outlived its step".to_owned());
    }
    sim.checks.observe_timers(&sim.store.t, now);
    Ok(())
}

/// What reaches a mission after a child moves out of it. `child.left` and
/// `child.joined` are written by the router, so neither exists before the router's
/// cursor has passed the move's event; and once the child has moved, the only entry
/// about it the old mission receives is `child.left`.
fn moves(sim: &mut Sim) -> Found {
    let t = &sim.store.t;
    let from = sim.checks.arrivals_seen;
    sim.checks.arrivals_seen = t.next_seq;
    for e in t.mailbox.range(from..).map(|(_, e)| e) {
        if let Occurrence::Moved { seq, joined } = e.occurrence
            && t.cursor < seq
        {
            let word = if joined { "joined" } else { "left" };
            return bad(
                "LeftWhenRouted",
                format!(
                    "child.{word} of move {seq} reached {} before the router passed the move",
                    e.mission
                ),
            );
        }
    }
    // A kernel timer about a child, armed or fired and waiting, sits only in the
    // mission that holds the child, so it is that mission that acts when it fires.
    // Each timer is about the child its mission held when it was first seen; one
    // about a child since handed to root or exited is stale and harmless.
    let armed = t.timers.keys().map(|(m, k)| (m, k.as_str(), "armed"));
    let fired = t.mailbox.values().filter_map(|e| match &e.occurrence {
        Occurrence::Timer { key, .. }
            if matches!(e.state, EntryState::Pending | EntryState::Held) =>
        {
            Some((&e.mission, key.as_str(), "fired"))
        }
        _ => None,
    });
    for (m, key, how) in armed.chain(fired) {
        let Some(name) = key
            .strip_prefix(TIMER_LOST)
            .and_then(|rest| rest.rsplit_once("/g"))
            .and_then(|(n, _)| ChildName::parse(n).ok())
        else {
            continue;
        };
        let slot = (m.clone(), key.to_owned());
        if !sim.checks.timer_child.contains_key(&slot)
            && let Some(row) = t.children.get(&(m.clone(), name.clone()))
        {
            sim.checks
                .timer_child
                .insert(slot.clone(), row.child.clone());
        }
        let Some(child) = sim.checks.timer_child.get(&slot) else {
            continue;
        };
        if let Some(row) = t.parent_of(child)
            && &row.mission != m
            && !row.mission.is_root()
        {
            return bad(
                "ChildTimersWithHolder",
                format!(
                    "{m} holds the {how} timer {key} about {child}, which {} holds",
                    row.mission
                ),
            );
        }
    }
    for (child, (old, name, move_seq, mark)) in &sim.moved {
        // A name the old mission has since given to another child is that child's:
        // entries about a child name the session they are about.
        let subject = child.to_string();
        let late = t.mailbox.range(*mark..).map(|(_, e)| e).find(|e| {
            &e.mission == old
                && e.subject == subject
                && matches!(&e.occurrence, Occurrence::Child { name: n, .. } if n == name)
        });
        if let Some(e) = late {
            return bad(
                "MoveCarriesEntries",
                format!(
                    "{old} received {} about {child} after it moved out (move {move_seq})",
                    e.key
                ),
            );
        }
    }
    Ok(())
}

/// At most one start of a name is in flight: planned, or started and not yet
/// reported by its session (the step that consumes the session's report writes the
/// start's result).
fn starts_in_flight(sim: &Sim) -> Found {
    let mut in_flight: BTreeMap<(&MissionId, &ChildName), usize> = BTreeMap::new();
    for fx in sim.store.t.effects.values() {
        let Intent::SessionStart { child, .. } = &fx.intent else {
            continue;
        };
        if matches!(fx.state, EffectState::Planned | EffectState::Started) {
            *in_flight.entry((&fx.mission, &child.name)).or_default() += 1;
        }
    }
    match in_flight.iter().find(|(_, c)| **c > 1) {
        Some(((m, n), c)) => bad(
            "OneStartInFlight",
            format!("{c} starts of {m}/{n} in flight"),
        ),
        None => Ok(()),
    }
}

/// The invariants the crate's own tests check, over the whole store.
#[allow(clippy::too_many_lines)]
fn tables(t: &Tables, seen: &mut Seen) -> Found {
    for (m, r) in &t.missions {
        let before = seen.revisions.insert(m.clone(), r.revision).unwrap_or(0);
        if r.revision < before {
            return bad(
                "RevisionMonotonic",
                format!("{m} went from {before} to {}", r.revision),
            );
        }
    }
    let mut parents: BTreeMap<&ChildRef, usize> = BTreeMap::new();
    for row in t.children.values() {
        if row.status.live() {
            *parents.entry(&row.child).or_default() += 1;
        }
        if row.child.as_str().is_empty() {
            return bad("ChildIdAlways", format!("{}/{}", row.mission, row.name));
        }
        if row.status.live()
            && t.missions
                .get(&row.mission)
                .is_none_or(|r| r.status == Status::Ended)
        {
            return bad(
                "NoOrphan",
                format!("{} live under ended {}", row.name, row.mission),
            );
        }
        let floor = t.generations.get(&(row.mission.clone(), row.name.clone()));
        if floor.is_none_or(|f| row.generation > *f) {
            return bad(
                "GenerationNeverResets",
                format!("{}/{} above its floor", row.mission, row.name),
            );
        }
    }
    if let Some((child, n)) = parents.iter().find(|(_, n)| **n > 1) {
        return bad("OneParent", format!("{child} is a live child of {n} rows"));
    }
    for (k, g) in &t.generations {
        let before = seen.generations.insert(k.clone(), *g).unwrap_or(0);
        if *g < before {
            return bad(
                "GenerationNeverResets",
                format!("{}/{} from {before} to {g}", k.0, k.1),
            );
        }
    }
    for fx in t.effects.values() {
        let status = t.missions.get(&fx.mission).map(|r| r.status);
        if fx.origin == Origin::Kernel
            && fx.command == Command::SessionStart
            && fx.state != EffectState::Failed
            && t.missions.get(&fx.mission).is_some_and(|r| !r.kept)
        {
            return bad("NoRestartUnlessKept", fx.key.address(&fx.mission));
        }
        if fx.command.start_bearing()
            && fx.state == EffectState::Planned
            && matches!(status, Some(Status::Ending | Status::Ended))
        {
            return bad("NoStartWhileEnding", fx.key.address(&fx.mission));
        }
    }
    for row in t.steps.values() {
        for k in &row.effects {
            if !t.effects.contains_key(&(row.mission.clone(), *k)) {
                return bad("KeyUnique", format!("a step names missing {k}"));
            }
        }
    }
    for ((m, once), key) in &t.once {
        let ran = t.effects.get(&(m.clone(), *key)).is_some_and(|fx| {
            fx.state != EffectState::Planned
                && !(fx.state == EffectState::Failed && fx.reason == Some(Reason::Duplicate))
        });
        if !ran {
            return bad("OnceClaimed", format!("{} names {key}", once.as_str()));
        }
    }
    let mut records = BTreeSet::new();
    let mut open: BTreeMap<&str, usize> = BTreeMap::new();
    for d in t.decisions.values() {
        if !records.insert((d.request.as_str(), d.reopen)) {
            return bad("DecisionIdentity", format!("{} twice", d.request));
        }
        if d.state != DecisionState::Open {
            continue;
        }
        *open.entry(d.request.as_str()).or_default() += 1;
        let ended = t
            .missions
            .get(&d.concerns)
            .is_some_and(|r| r.status == Status::Ended);
        if !ended {
            seen.open_before_end.insert(d.id.clone());
        } else if !d.concerns.is_root() {
            // The one exemption: an outcome question opened after its mission ended
            // (an effect it started is observed later). It is the person's and a
            // record only, so it offers no retry.
            let after_end =
                d.kind == DecisionKind::UncertainOutcome && !seen.open_before_end.contains(&d.id);
            if !after_end {
                return bad(
                    "WithdrawnNeverApplies",
                    format!("{} open after the end", d.request),
                );
            }
            if d.stage != Stage::Person || d.choices.iter().any(|c| c.id == "retry") {
                return bad(
                    "WithdrawnNeverApplies",
                    format!(
                        "{} opened after the end is not the person's record",
                        d.request
                    ),
                );
            }
        }
        let status = t.missions.get(&d.mission).map(|r| r.status);
        if d.stage != Stage::Person && d.stage != Stage::Deadline && status != Some(Status::Active)
        {
            return bad(
                "StagePassesAtOnce",
                format!("{} held at {:?}", d.request, d.stage),
            );
        }
    }
    if let Some((r, n)) = open.iter().find(|(_, n)| **n > 1) {
        return bad("DecisionIdentity", format!("{n} open records of {r}"));
    }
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
        return bad(
            "NoLostEntry",
            format!("{} waits in ended {}", e.key, e.mission),
        );
    }
    // Root never steps: the only entries about children it holds are those of the
    // children handed to it (which wait for the person), never an exited child's.
    for r in t.children.values() {
        if r.mission.is_root() && r.status == ChildStatus::Handed {
            seen.handed.insert(r.name.clone());
        }
    }
    // A handed entry keeps its child's name; its key names the mission it came from.
    let handed_here = |e: &Entry, name: &ChildName| {
        e.key
            .strip_prefix("handed/")
            .and_then(|rest| rest.split_once('/'))
            .and_then(|(from, _)| MissionId::parse(from).ok())
            .is_some_and(|from| seen.handed.contains(&ChildName::handed(&from, name)))
    };
    if let Some(e) = t.mailbox.values().find(|e| {
        e.mission.is_root()
            && matches!(e.state, EntryState::Pending | EntryState::Held)
            && matches!(&e.occurrence, Occurrence::Child { name, .. } if !handed_here(e, name))
    }) {
        return bad(
            "RootHoldsOnlyHanded",
            format!("root holds {} about a child it was not handed", e.key),
        );
    }
    Ok(())
}

fn row_of<'a>(t: &'a Tables, address: &str) -> Option<&'a EffectRow> {
    let (m, k) = address.split_once("#fx=")?;
    let m = MissionId::parse(m.strip_prefix("mission/")?).ok()?;
    let k: EffectKey = k.parse().ok()?;
    t.effects.get(&(m, k))
}

/// A failure the outside itself reported: the effect ran and failed.
fn failed_outside(row: &EffectRow) -> bool {
    row.reason == Some(Reason::Named("refused".to_owned()))
}

fn resolved_by_person(row: &EffectRow) -> bool {
    matches!(row.resolved_by, Some(ResolvedBy::Decision(_)))
}

#[allow(clippy::too_many_lines)]
fn outside(sim: &Sim, tx: Tx, before: &Snapshot, after: &Snapshot) -> Found {
    let t = &sim.store.t;
    let rules = Config::default();
    for (address, n) in &after.performed {
        if *n > 1 {
            return bad("OperationOnce", format!("{address} carried out {n} times"));
        }
        if before.performed.get(address).copied().unwrap_or(0) < *n {
            let state = row_of(t, address).map(|r| r.state);
            let was = {
                let (m, k) = address.split_once("#fx=").unwrap_or_default();
                MissionId::parse(m.strip_prefix("mission/").unwrap_or_default())
                    .ok()
                    .zip(k.parse::<EffectKey>().ok())
                    .and_then(|key| before.fx.get(&key))
                    .map(|v| v.0)
            };
            if !matches!(was, Some(EffectState::Started | EffectState::Unknown)) {
                return bad(
                    "IntentBeforeEffect",
                    format!("{address} carried out while its row was {was:?} (now {state:?})"),
                );
            }
        }
    }
    for row in t.effects.values() {
        if row.state == EffectState::Failed && !resolved_by_person(row) && !failed_outside(row) {
            let address = row.key.address(&row.mission);
            if sim.world.performed.get(&address).copied().unwrap_or(0) > 0 {
                return bad(
                    "FailedIsFinal",
                    format!("{address} is failed and was carried out"),
                );
            }
            if let Some(r) = sim.store.requests.get(&address)
                && matches!(r.state, ReqState::Queued | ReqState::Claimed)
            {
                return bad(
                    "FailedIsFinal",
                    format!("{address} is failed and its request can still be taken"),
                );
            }
        }
        if row.state == EffectState::Unknown
            && row.command == Command::SessionStart
            && let Some(child) = t
                .children
                .values()
                .find(|r| r.mission == row.mission && r.start_fx == Some(row.key))
            && matches!(
                child.status,
                ChildStatus::Running | ChildStatus::Paused | ChildStatus::Exited
            )
        {
            // A report from the session, or the outside seen with no process
            // running, is an observation; anything else is the kernel guessing.
            let proc = sim.world.procs.get(&child.child);
            let observed = proc.is_some_and(|p| p.started_reported || p.exit_reported)
                || (child.status == ChildStatus::Exited && proc.is_none_or(|p| !p.alive));
            if !observed {
                return bad(
                    "UnknownStartStaysStarting",
                    format!(
                        "{} is unknown and its child is {:?}",
                        row.key.address(&row.mission),
                        child.status
                    ),
                );
            }
        }
    }
    // Rows that started in this transaction.
    for ((m, k), (state, _, _)) in &after.fx {
        let was = before.fx.get(&(m.clone(), *k)).map(|v| v.0);
        if *state != EffectState::Started || was != Some(EffectState::Planned) {
            continue;
        }
        let Some(row) = t.effects.get(&(m.clone(), *k)) else {
            continue;
        };
        if let Some(blocker) = t.effects.values().find(|other| {
            &other.mission == m
                && other.key != *k
                && other.state == EffectState::Unknown
                && blocked_by_unknown(&row.intent, other, &rules)
        }) {
            return bad(
                "UnknownPendingRefused",
                format!(
                    "{} started while {} is unknown",
                    k.address(m),
                    blocker.key.address(m)
                ),
            );
        }
        let status = t.missions.get(m).map(|r| r.status);
        if row.command.start_bearing() && status != Some(Status::Active) {
            return bad(
                "StartRechecked",
                format!("{} started while {m} is {status:?}", k.address(m)),
            );
        }
        let ours = if row.command == Command::SessionStart {
            t.children
                .values()
                .any(|r| &r.mission == m && r.start_fx == Some(*k))
        } else {
            row.intent
                .target_child()
                .is_none_or(|c| t.parent_of(c).is_some_and(|r| &r.mission == m))
        };
        if !ours {
            return bad(
                "StartRechecked",
                format!("{} started on a child that is not {m}'s", k.address(m)),
            );
        }
        if row.command != Command::SessionStart
            && row.command.class() == vapor_kernel::effects::Class::Outside
            && !sim.store.requests.contains_key(&k.address(m))
            && tx == Tx::Start
        {
            return bad(
                "FailedIsFinal",
                format!("{} started without its request", k.address(m)),
            );
        }
    }
    // A session runs as one process at a time.
    let mut alive: BTreeMap<u64, Vec<&ChildRef>> = BTreeMap::new();
    for (s, p) in &sim.world.procs {
        if p.alive {
            alive.entry(p.lineage).or_default().push(s);
        }
    }
    if let Some((_, procs)) = alive.iter().find(|(_, v)| v.len() > 1) {
        return bad(
            "OneLiveGeneration",
            format!("{} processes of one child run at once", procs.len()),
        );
    }
    // Every running process is some row's child.
    for (s, p) in &sim.world.procs {
        if p.alive
            && !t
                .children
                .values()
                .any(|r| &r.child == s && (r.status.live() || r.status == ChildStatus::Handed))
        {
            return bad(
                "ExitAccounted",
                format!("{s} runs and no child row names it"),
            );
        }
    }
    // The end leaves no entry about a child behind.
    for (m, (_, status)) in &after.missions {
        let was = before.missions.get(m).map(|v| v.1);
        if *status != Status::Ended || was == Some(Status::Ended) {
            continue;
        }
        for (mm, seq) in &before.child_pending {
            // An entry about a child that has since moved stays with the mission it
            // was logged for; only the mission's own children count.
            if mm == m
                && t.mailbox.get(seq).is_some_and(|e| {
                    &e.mission == m
                        && e.state == EntryState::Dropped
                        && e.reason.as_deref() == Some("ended")
                        && matches!(&e.occurrence, Occurrence::Child { name, .. }
                            if t.children.contains_key(&(m.clone(), name.clone())))
                })
            {
                let key = t
                    .mailbox
                    .get(seq)
                    .map(|e| e.key.clone())
                    .unwrap_or_default();
                let rows: Vec<String> = t
                    .children
                    .values()
                    .map(|r| format!("{}/{}={:?}", r.mission, r.name, r.status))
                    .collect();
                return bad(
                    "NoPendingAfterEnd",
                    format!("{m} ended with child entry {seq} ({key}) waiting; rows {rows:?}"),
                );
            }
        }
    }
    let mut reserved: BTreeMap<&ChildRef, usize> = BTreeMap::new();
    for (_, s) in t.reservations.keys() {
        *reserved.entry(s).or_default() += 1;
    }
    if let Some((s, n)) = reserved.iter().find(|(_, n)| **n > 1) {
        return bad("FuelNeverNegative", format!("{s} reserved in {n} missions"));
    }
    Ok(())
}

/// How long each supervision timer runs, in awake seconds.
fn supervision_length(key: &str) -> Option<u64> {
    if key.starts_with(vapor_kernel::step::TIMER_LOST) || key == vapor_kernel::step::TIMER_HANDOVER
    {
        Some(120)
    } else if key == vapor_kernel::step::TIMER_STOP_NOW {
        Some(60)
    } else {
        None
    }
}

fn timers(sim: &Sim, tx: Tx, before: &Snapshot, after: &Snapshot, now: Now) -> Found {
    // A supervision timer is set on awake time, its length from now.
    for ((m, key), (due, clock)) in &after.timers {
        if before.timers.get(&(m.clone(), key.clone())) == Some(&(*due, *clock)) {
            continue;
        }
        // A move carries a timer as it was set, from the mission it left.
        let carried = tx == Tx::Move
            && before
                .timers
                .iter()
                .any(|((mm, k), v)| mm != m && k == key && *v == (*due, *clock));
        if carried {
            continue;
        }
        if let Some(length) = supervision_length(key)
            && (*clock != Clock::Awake || *due != now.awake + length)
        {
            return bad(
                "SupervisionAwake",
                format!(
                    "{m} {key} set due {due} on {clock:?} time at awake {}, calendar {}",
                    now.awake, now.calendar
                ),
            );
        }
    }
    if tx != Tx::Timers {
        return Ok(());
    }
    for ((m, key), (due, clock)) in &before.timers {
        if after.timers.contains_key(&(m.clone(), key.clone())) {
            continue;
        }
        let set = sim.checks.timers.get(&(m.clone(), key.clone(), *due));
        match clock {
            Clock::Calendar => {
                if now.calendar < *due {
                    return bad(
                        "SupervisionAwake",
                        format!("{m} {key} fired at calendar {} before {due}", now.calendar),
                    );
                }
            }
            Clock::Awake => {
                let length = if key.starts_with(vapor_kernel::step::TIMER_LOST)
                    || key == vapor_kernel::step::TIMER_HANDOVER
                {
                    120
                } else if key == vapor_kernel::step::TIMER_STOP_NOW {
                    60
                } else {
                    0
                };
                let from = set.map_or(0, |n| n.awake);
                if now.awake < from + length {
                    return bad(
                        "SupervisionAwake",
                        format!(
                            "{m} {key} fired {} awake seconds after it was set, not {length}",
                            now.awake.saturating_sub(from)
                        ),
                    );
                }
            }
        }
    }
    Ok(())
}

fn decisions(sim: &Sim, tx: Tx, before: &Snapshot, after: &Snapshot) -> Found {
    let t = &sim.store.t;
    for (id, (state, _, answer)) in &after.decisions {
        let was = before.decisions.get(id);
        if was.is_some_and(|w| w.0 == DecisionState::Withdrawn) && *state == DecisionState::Answered
        {
            return bad(
                "WithdrawnNeverApplies",
                format!("{id} answered after withdrawal"),
            );
        }
        if *state != DecisionState::Answered || was.is_some_and(|w| w.0 == DecisionState::Answered)
        {
            continue;
        }
        let Some((choice, stage)) = answer else {
            continue;
        };
        let Some(d) = t.decisions.get(id) else {
            continue;
        };
        let offered = d.choices.iter().find(|c| &c.id == choice);
        let person_only = d.kind.person_only() || offered.is_some_and(|c| c.person);
        match stage {
            Stage::Person => {
                if !matches!(tx, Tx::Answer | Tx::Commit | Tx::Locked) {
                    return bad(
                        "IssuerFromArrival",
                        format!("{id} answered as the person by {}", tx.name()),
                    );
                }
                if tx == Tx::Answer && !sim.person_answers.contains(id) && was.is_some() {
                    // Answered as the person in a transaction the person did not run.
                    return bad("IssuerFromArrival", format!("{id}"));
                }
            }
            Stage::Deadline => {
                if !offered.is_some_and(|c| c.safe) {
                    return bad(
                        "PersonOnlyChoices",
                        format!("{id}: the deadline chose {choice}"),
                    );
                }
            }
            _ => {
                if person_only {
                    return bad(
                        "PersonOnlyChoices",
                        format!("{id}: stage {stage:?} chose {choice}"),
                    );
                }
            }
        }
    }
    if tx == Tx::Move {
        for d in t.decisions.values() {
            if d.state != DecisionState::Open || d.kind == DecisionKind::UncertainOutcome {
                continue;
            }
            if let Ok(s) = ChildRef::parse(&d.about)
                && let Some(row) = t.parent_of(&s)
                && row.status.live()
                && !d.concerns.is_root()
                && d.concerns != row.mission
            {
                return bad(
                    "DecisionFollowsMove",
                    format!(
                        "{} about {s} is open in {} after it moved",
                        d.id, d.concerns
                    ),
                );
            }
        }
    }
    Ok(())
}

fn fuel(sim: &Sim, before: &Snapshot, after: &Snapshot) -> Found {
    for (m, (budget, spent)) in &sim.store.fuel {
        if spent > budget {
            return bad(
                "FuelNeverNegative",
                format!("{m} spent {spent} of {budget}"),
            );
        }
    }
    for ((m, k), (state, _, _)) in &after.fx {
        if *state != EffectState::Planned || before.fx.contains_key(&(m.clone(), *k)) {
            continue;
        }
        let empty =
            sim.store.t.missions.get(m).is_some_and(|r| {
                !r.held.0.is_empty() && r.held.0.iter().all(|g| g.fuel == Some(0))
            });
        let starts = sim
            .store
            .t
            .effects
            .get(&(m.clone(), *k))
            .is_some_and(|r| r.command.start_bearing());
        if empty && starts {
            return bad(
                "FuelNeverNegative",
                format!("{} planned with no fuel left", k.address(m)),
            );
        }
    }
    Ok(())
}

/// The checks after a commit: the rows it read are the rows it committed over, a
/// person's authority comes only from the person's path, and supervision restarts
/// exactly as the window allows.
pub(crate) fn after_commit(
    sim: &Sim,
    m: &MissionId,
    at_prepare: &ReadSet,
    at_commit: &ReadSet,
    out: &Committed,
) -> Found {
    let wrote = !matches!(out, Committed::Stale);
    if wrote && let Some(what) = at_prepare.differs(at_commit) {
        return bad(
            "CommitConditional",
            format!("{m}: the step committed over {what}, which changed after it was prepared"),
        );
    }
    let Committed::Step(n) = out else {
        return Ok(());
    };
    // No entry about a child is consumed by a mission that does not hold it. Root
    // holds handed children under its own names and is checked by its own rule.
    if let Some(Occurrence::Child { name, .. }) = at_commit.entry.as_ref().map(|e| &e.occurrence)
        && !m.is_root()
        && !at_commit.children.iter().any(|r| &r.name == name)
    {
        return bad(
            "MoveCarriesEntries",
            format!("{m} stepped an entry about {name}, a child it does not hold"),
        );
    }
    let t = &sim.store.t;
    // A Decision the handlers were asked and did not answer passes to the person.
    if let Some(Occurrence::Decision {
        id,
        event: DecisionEvent::Asked,
    }) = at_prepare.entry.as_ref().map(|e| &e.occurrence)
        && let Some(d) = t.decisions.get(id)
        && d.state == DecisionState::Open
        && d.stage != Stage::Person
    {
        return bad(
            "UnansweredStagePasses",
            format!("{id} stays at {:?} after its handlers were asked", d.stage),
        );
    }
    let claim = at_prepare.record.as_ref().map_or(1, |r| r.claim);
    let effects: Vec<&EffectRow> = t
        .steps
        .get(&(m.clone(), claim, *n))
        .map(|s| {
            s.effects
                .iter()
                .filter_map(|k| t.effects.get(&(m.clone(), *k)))
                .collect()
        })
        .unwrap_or_default();
    let from_person = at_prepare
        .entry
        .as_ref()
        .is_some_and(|e| matches!(e.issuer.kind(), IssuerKind::Person));
    if !from_person && let Some(fx) = effects.iter().find(|fx| fx.origin == Origin::Person) {
        return bad(
            "IssuerFromArrival",
            format!("{} carries the person's authority", fx.key.address(m)),
        );
    }
    restart_window(at_prepare, &effects)
}

/// A restatement of the restart rule: a failed exit of a transient session child of
/// a kept, active mission whose start is known restarts it while fewer than its limit
/// of restarts fell in its window, which closes after its length of awake time.
fn restart_window(read: &ReadSet, effects: &[&EffectRow]) -> Found {
    let Some(entry) = &read.entry else {
        return Ok(());
    };
    let Occurrence::Child {
        name,
        change: ChildChange::Exited { generation },
    } = &entry.occurrence
    else {
        return Ok(());
    };
    let failed = !matches!(
        entry.body.get("reason").and_then(Value::as_str),
        Some("finished" | "stopped")
    );
    let Some(row) = read.children.iter().find(|r| &r.name == name) else {
        return Ok(());
    };
    let Some(record) = &read.record else {
        return Ok(());
    };
    let start_unknown = row.start_fx.is_some_and(|k| {
        read.effects
            .iter()
            .any(|e| e.key == k && e.state == EffectState::Unknown)
    });
    let qualifies = failed
        && row.generation == *generation
        && row.status.live()
        && row.kind == ChildKind::Session
        && row.restart == Restart::Transient
        && record.kept
        && record.status == Status::Active
        && !start_unknown;
    if !qualifies {
        return Ok(());
    }
    let closed = row
        .window_start
        .is_none_or(|w| read.now.awake.saturating_sub(w) >= row.window_secs);
    let count = if closed { 0 } else { row.restarts };
    let expected = count < row.max_restarts;
    let observed = effects.iter().any(|fx| {
        fx.origin == Origin::Kernel
            && matches!(&fx.intent, Intent::SessionStart { child, .. } if &child.name == name)
    });
    match (expected, observed) {
        (false, true) => bad(
            "RestartBound",
            format!(
                "{name} restarted past {count} of {} in its window",
                row.max_restarts
            ),
        ),
        (true, false) => bad(
            "RestartBound",
            format!(
                "{name} not restarted with {count} of {} in its window ({} awake seconds after it opened)",
                row.max_restarts,
                row.window_start
                    .map_or(0, |w| read.now.awake.saturating_sub(w))
            ),
        ),
        _ => Ok(()),
    }
}

/// What must hold once the run is at rest.
pub(crate) fn at_rest(sim: &Sim) -> Found {
    let t = &sim.store.t;
    if let Some(row) = t
        .effects
        .values()
        .find(|r| matches!(r.state, EffectState::Planned | EffectState::Started))
    {
        return bad(
            "EffectsSettled",
            format!(
                "{} is {:?} at rest",
                row.key.address(&row.mission),
                row.state
            ),
        );
    }
    for address in sim.world.performed.keys() {
        if let Some(row) = row_of(t, address)
            && row.state == EffectState::Failed
            && !resolved_by_person(row)
            && !failed_outside(row)
        {
            return bad("FailedIsFinal", format!("{address} ran and is failed"));
        }
    }
    for r in t.missions.values() {
        if r.id.is_root() || r.kept || r.status != Status::Active {
            continue;
        }
        let m = &r.id;
        let rows: Vec<&ChildRow> = t.children.values().filter(|c| &c.mission == m).collect();
        let supervision_open = t.decisions.values().any(|d| {
            d.state == DecisionState::Open
                && d.kind == DecisionKind::Supervision
                && (&d.concerns == m || &d.mission == m)
        });
        let waiting = t
            .mailbox
            .values()
            .any(|e| &e.mission == m && matches!(e.state, EntryState::Pending | EntryState::Held));
        let starting = t.effects.values().any(|fx| {
            &fx.mission == m
                && fx.command.start_bearing()
                && matches!(fx.state, EffectState::Planned | EffectState::Started)
        });
        if !rows.is_empty()
            && rows.iter().all(|c| !c.status.live())
            && !supervision_open
            && !waiting
            && !starting
        {
            return bad(
                "EphemeralEndsAtRest",
                format!("{m} is not kept, has nothing left, and has not ended"),
            );
        }
    }
    // At rest, no live row stands for a session that exited and said so: its exit
    // reaches whichever mission holds the child, also across a move.
    for row in t.children.values() {
        // A move takes only a running or paused child.
        if row.mission.is_root()
            || !matches!(row.status, ChildStatus::Running | ChildStatus::Paused)
            || row.kind != ChildKind::Session
        {
            continue;
        }
        let exited = sim
            .world
            .procs
            .get(&row.child)
            .is_some_and(|p| !p.alive && p.exit_reported && p.generation == row.generation);
        // A paused mission steps no normal entry: its exit entry still waits.
        let waits = t.mailbox.values().any(|e| {
            e.mission == row.mission
                && matches!(e.state, EntryState::Pending | EntryState::Held)
                && matches!(&e.occurrence, Occurrence::Child { name, .. } if *name == row.name)
        });
        if exited && !waits {
            return bad(
                "ExitReflected",
                format!(
                    "{}/{} is {:?} for a session that exited",
                    row.mission, row.name, row.status
                ),
            );
        }
    }
    let _ = Outcome::Failed;
    Ok(())
}
