// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The kernel's tables as values: the reference semantics of `mission_actors`,
//! `mission_mailbox`, `mission_children`, `mission_steps`, `mission_effects`,
//! `mission_once`, `decisions`, and `mission_timers`. Every transaction in this crate
//! reads them and writes them in place after its checks pass, so a transaction that
//! is refused, or not run because the daemon stopped first, changed nothing. The
//! store keeps the same rows in `vapor.db` in a later slice.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::decisions::{Decision, DecisionState};
use crate::effects::{EffectRow, EffectState, Outcome, PromptRef, Restart};
use crate::grants::{GrantSet, MAX_NESTING, Pattern, held};
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId, OnceKey};
use crate::mailbox::{
    Accepted, Arrival, Entry, EntryState, Issuer, Lane, MAX_CONTROL, MAX_NORMAL, Occurrence,
};
use crate::{Config, Rule};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    /// From the step that consumed the end until every child is observed gone or
    /// handed to root. Released readers that know three statuses see `active`.
    Ending,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    Person,
    Supervision,
    StepLimit,
    ProgramFailed,
    Vocabulary,
}

/// One row of `mission_actors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionRecord {
    pub id: MissionId,
    pub name: Option<String>,
    pub parent: MissionId,
    pub kept: bool,
    pub status: Status,
    /// Awake seconds when the end began.
    pub ending_since: Option<u64>,
    pub ending_outcome: Option<Outcome>,
    pub outcome: Option<Outcome>,
    /// Why it ended `failed`, when the kernel ended it (an ephemeral mission whose
    /// first start never ran).
    pub outcome_reason: Option<String>,
    /// Levels below root: root is 0, its children 1.
    pub depth: usize,
    pub pause_reason: Option<PauseReason>,
    pub revision: u64,
    /// The number of the mission's current claim by a host; 1 until a mission can
    /// move between hosts. Steps and effect keys carry it.
    pub claim: u64,
    pub step: u64,
    pub definition_hash: String,
    pub state: Map<String, Value>,
    /// The pinned definition's `grants.mission`.
    pub grants: GrantSet,
    /// What it holds: `grants` met with its parent's held grants.
    pub held: GrantSet,
    /// Logged event types the pinned definition subscribes to.
    pub subscriptions: Vec<Pattern>,
}

impl MissionRecord {
    /// A new active mission at revision 0, holding its grants met with its parent's.
    #[must_use]
    pub fn new(
        id: MissionId,
        parent: MissionId,
        kept: bool,
        grants: GrantSet,
        parent_held: &GrantSet,
        depth: usize,
    ) -> Self {
        let held = held(&grants, parent_held);
        Self {
            id,
            name: None,
            parent,
            kept,
            status: Status::Active,
            ending_since: None,
            ending_outcome: None,
            outcome: None,
            outcome_reason: None,
            depth,
            pause_reason: None,
            revision: 0,
            claim: 1,
            step: 0,
            definition_hash: crate::vocabulary::DEFAULT_DEFINITION.to_owned(),
            state: Map::new(),
            grants,
            held,
            subscriptions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildKind {
    Session,
    Mission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildStatus {
    Starting,
    Running,
    Paused,
    Stopping,
    /// Reported lost and not observed gone: its process may still run.
    Lost,
    Exited,
    /// Handed to root at the end timeout.
    Handed,
}

impl ChildStatus {
    /// A child in one of these keeps its parent from ending.
    #[must_use]
    pub fn live(self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Running | Self::Paused | Self::Stopping | Self::Lost
        )
    }
}

/// One row of `mission_children`: a logical child, one name within one mission,
/// which several session records may carry over its life.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRow {
    pub mission: MissionId,
    pub name: ChildName,
    /// Never empty: a start mints it when it is planned.
    pub child: ChildRef,
    pub kind: ChildKind,
    pub restart: Restart,
    pub max_restarts: u32,
    pub window_secs: u64,
    /// Automatic restarts within the open window.
    pub restarts: u32,
    /// Awake seconds when the restart window opened, at the first restart after the
    /// previous window closed.
    pub window_start: Option<u64>,
    pub generation: u32,
    pub status: ChildStatus,
    pub exit_reason: Option<Outcome>,
    pub start_fx: Option<EffectKey>,
    pub prompt: PromptRef,
    /// The start's harness and folder, which a restart carries over.
    pub harness: Option<String>,
    pub cwd: Option<String>,
    /// The child template it takes when that is not the one its name names.
    pub template: Option<ChildName>,
}

/// A child's stay in a mission from a log sequence on, so an event is routed to the
/// mission the child belonged to when the event happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stay {
    pub child: ChildRef,
    pub mission: MissionId,
    pub name: ChildName,
    pub from_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogKind {
    NeedsYou {
        on: bool,
        generation: u32,
    },
    Other(String),
    SessionEnded {
        generation: u32,
        reason: Outcome,
    },
    Moved {
        child: ChildRef,
        from: MissionId,
        to: MissionId,
    },
    SessionStarted {
        generation: u32,
    },
}

/// A row of the shared event log, as far as the router reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEvent {
    pub seq: u64,
    pub kind: LogKind,
    pub session: Option<ChildRef>,
    pub mission: Option<MissionId>,
    pub subject: String,
    pub at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Committed,
    Aborted,
}

/// One row of `mission_steps` (or `mission_step_aborts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRow {
    pub mission: MissionId,
    pub claim: u64,
    pub step: Option<u64>,
    pub entry: u64,
    pub entry_key: String,
    pub definition: String,
    pub revision_before: u64,
    pub revision_after: u64,
    pub handler: String,
    pub outcome: StepOutcome,
    pub reason: Option<String>,
    pub effects: Vec<EffectKey>,
}

/// Which clock a timer's due time is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    Awake,
    Calendar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timer {
    pub due: u64,
    pub clock: Clock,
}

/// Every kernel table, in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tables {
    pub missions: BTreeMap<MissionId, MissionRecord>,
    pub mailbox: BTreeMap<u64, Entry>,
    /// UNIQUE(`mission`, `key`): the entry an occurrence went to.
    pub keys: BTreeMap<(MissionId, String), u64>,
    pub next_seq: u64,
    pub children: BTreeMap<(MissionId, ChildName), ChildRow>,
    /// The highest generation each child name of a mission has had. It outlives the
    /// row (a move or a hand-over removes the row), so a name used again continues
    /// counting and its events never take an earlier generation's keys.
    pub generations: BTreeMap<(MissionId, ChildName), u32>,
    pub stays: Vec<Stay>,
    /// Keyed by mission, claim, and step.
    pub steps: BTreeMap<(MissionId, u64, u64), StepRow>,
    pub aborts: Vec<StepRow>,
    pub effects: BTreeMap<(MissionId, EffectKey), EffectRow>,
    pub once: BTreeMap<(MissionId, OnceKey), EffectKey>,
    pub decisions: BTreeMap<DecisionId, Decision>,
    pub timers: BTreeMap<(MissionId, String), Timer>,
    /// Fuel reserved for a session in a kept mission, one owner at a time.
    pub reservations: BTreeMap<(MissionId, ChildRef), u64>,
    /// The shared event log (the kernel appends moves and reads the rest).
    pub log: Vec<LogEvent>,
    /// The router's cursor: how many log events it has routed.
    pub cursor: u64,
}

impl Tables {
    /// Tables holding only root, with the person's grants.
    #[must_use]
    pub fn new(root_grants: GrantSet) -> Self {
        let mut tables = Self {
            next_seq: 1,
            ..Self::default()
        };
        let root = MissionId::root();
        let mut record = MissionRecord::new(
            root.clone(),
            root.clone(),
            true,
            root_grants.clone(),
            &root_grants,
            0,
        );
        record.held = root_grants;
        tables.missions.insert(root, record);
        tables
    }

    /// Adds a mission (as `mission.start` or the person would) with its
    /// `mission.started` entry, in one transaction. Refused when the parent is
    /// missing, the mission would sit more than [`MAX_NESTING`] levels below root,
    /// or what it would hold has more grants than the bound.
    pub fn create_mission(
        &mut self,
        id: MissionId,
        parent: MissionId,
        kept: bool,
        grants: GrantSet,
        calendar: u64,
        config: &Config,
    ) -> Option<()> {
        if self.missions.contains_key(&id) {
            return None;
        }
        let parent_record = self.missions.get(&parent)?;
        let depth = parent_record.depth.saturating_add(1);
        let record =
            MissionRecord::new(id.clone(), parent, kept, grants, &parent_record.held, depth);
        if depth > MAX_NESTING || !record.held.bounded() {
            return None;
        }
        self.missions.insert(id.clone(), record);
        self.accept(
            Arrival {
                mission: id.clone(),
                issuer: Issuer::kernel(),
                occurrence: Occurrence::Started,
                subject: id.address(),
                body: Value::Null,
                at: calendar,
                coalesce_state: false,
                hold: None,
            },
            config,
        );
        Some(())
    }

    /// Raises `mission`'s revision: every transaction that writes a row a step reads
    /// does, so a step prepared before it does not commit.
    pub fn touch(&mut self, mission: &MissionId) {
        if let Some(r) = self.missions.get_mut(mission) {
            r.revision = r.revision.saturating_add(1);
        }
    }

    /// Writes a child row and raises its name's generation floor.
    pub fn put_child(&mut self, row: ChildRow) {
        let key = (row.mission.clone(), row.name.clone());
        let floor = self.generations.entry(key.clone()).or_insert(0);
        *floor = (*floor).max(row.generation);
        self.children.insert(key, row);
    }

    /// The generation a new start of `name` in `mission` takes.
    #[must_use]
    pub fn next_generation(&self, mission: &MissionId, name: &ChildName, config: &Config) -> u32 {
        let key = (mission.clone(), name.clone());
        let row = self.children.get(&key).map_or(0, |r| r.generation);
        let floor = if config.on(Rule::GenerationFloor) {
            self.generations.get(&key).copied().unwrap_or(0)
        } else {
            0
        };
        row.max(floor).saturating_add(1)
    }

    /// The newest record of a Decision's request.
    #[must_use]
    pub fn decision_for(&self, request: &str) -> Option<&Decision> {
        self.decisions
            .values()
            .filter(|d| d.request == request)
            .max_by_key(|d| d.reopen)
    }

    /// The mission that holds `child` now.
    #[must_use]
    pub fn parent_of(&self, child: &ChildRef) -> Option<&ChildRow> {
        self.children
            .values()
            .find(|row| &row.child == child && row.status != ChildStatus::Handed)
            .or_else(|| self.children.values().find(|row| &row.child == child))
    }

    /// The child row and mission a session belonged to at log sequence `seq`.
    #[must_use]
    pub fn stay_at(&self, child: &ChildRef, seq: u64) -> Option<&Stay> {
        self.stays
            .iter()
            .filter(|s| &s.child == child && s.from_seq <= seq)
            .max_by_key(|s| s.from_seq)
    }

    /// Appends one event to the log and returns its sequence.
    pub fn append_log(
        &mut self,
        kind: LogKind,
        session: Option<ChildRef>,
        mission: Option<MissionId>,
        at: u64,
    ) -> u64 {
        let seq = self.log.len() as u64 + 1;
        let subject = session
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| mission.as_ref().map(MissionId::address))
            .unwrap_or_default();
        self.log.push(LogEvent {
            seq,
            kind,
            session,
            mission,
            subject,
            at,
        });
        seq
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    /// Accepts an arrival into its mission's mailbox: a new entry, or nothing for a
    /// repeat of the same occurrence, or a fold into a pending entry or the overflow
    /// entry. While the mission is ended, the entry is recorded dropped.
    pub fn accept(&mut self, arrival: Arrival, config: &Config) -> Accepted {
        let Some(record) = self.missions.get(&arrival.mission) else {
            return Accepted::NoMission;
        };
        let status = record.status;
        let mut key = arrival.occurrence.key(config);
        // A request is keyed on (mission, issuer, request id): a duplicate is only
        // ever the same issuer's own retry.
        if let Occurrence::Command { request } | Occurrence::Control { request, .. } =
            &arrival.occurrence
            && config.on(crate::Rule::KeysByIssuer)
        {
            key = format!("req/{}/{request}", arrival.issuer.key_part());
        }
        let mission = arrival.mission.clone();
        // The idempotency lookup comes first, within the issuer's own keys.
        if self.keys.contains_key(&(mission.clone(), key.clone())) {
            return Accepted::Duplicate;
        }
        // One admission path: every arrival is held to the who-may-issue table by
        // its issuer before anything is written.
        if let Err(reason) = crate::vocabulary::admit(
            &arrival.issuer,
            &arrival.mission,
            &arrival.occurrence,
            &arrival.body,
            config,
        ) {
            return Accepted::Refused(reason);
        }
        let lane = arrival.occurrence.lane();
        let kind = arrival.occurrence.kind();
        let reopening = matches!(
            arrival.occurrence,
            Occurrence::Control {
                command: crate::mailbox::Control::Reopened,
                ..
            }
        );
        if status == Status::Ended && !reopening {
            let seq = self.insert(arrival, key, EntryState::Dropped, None);
            if let Some(e) = self.mailbox.get_mut(&seq) {
                e.reason = Some("ended".to_owned());
            }
            return Accepted::Dropped(seq);
        }
        let waiting = |lane_wanted: Lane, t: &Tables| {
            t.mailbox
                .values()
                .filter(|e| {
                    e.mission == mission
                        && e.lane == lane_wanted
                        && matches!(e.state, EntryState::Pending | EntryState::Held)
                })
                .count()
        };
        if lane == Lane::Control {
            if waiting(Lane::Control, self) >= MAX_CONTROL {
                return Accepted::ControlFull;
            }
            let seq = self.insert(arrival, key, EntryState::Pending, None);
            return Accepted::New(seq);
        }
        if arrival.coalesce_state {
            let into = self
                .mailbox
                .values()
                .find(|e| {
                    e.mission == mission
                        && e.state == EntryState::Pending
                        && e.kind == kind
                        && e.subject == arrival.subject
                        && e.coalesce.as_deref() == Some("state")
                })
                .map(|e| e.seq);
            if let Some(seq) = into {
                self.fold(seq, &mission, key, arrival.body, arrival.at);
                return Accepted::Coalesced(seq);
            }
        }
        if let Some((coalesce, child)) = &arrival.hold {
            let into = self
                .mailbox
                .values()
                .find(|e| {
                    e.mission == mission
                        && e.state == EntryState::Held
                        && e.coalesce.as_ref() == Some(coalesce)
                })
                .map(|e| e.seq);
            if let Some(seq) = into {
                self.fold(seq, &mission, key, arrival.body, arrival.at);
                return Accepted::Coalesced(seq);
            }
            if waiting(Lane::Normal, self) < MAX_NORMAL {
                let held_by = Some((coalesce.clone(), child.clone()));
                let seq = self.insert(arrival, key, EntryState::Held, held_by);
                return Accepted::New(seq);
            }
        }
        if waiting(Lane::Normal, self) >= MAX_NORMAL {
            let into = self
                .mailbox
                .values()
                .find(|e| {
                    e.mission == mission
                        && e.state == EntryState::Pending
                        && matches!(&e.occurrence, Occurrence::Overflow { kind: k, .. } if *k == kind)
                })
                .map(|e| e.seq);
            if let Some(seq) = into {
                self.fold(seq, &mission, key, Value::Null, arrival.at);
                return Accepted::Overflow(seq);
            }
            let first_seq = self.next_seq;
            let overflow = Arrival {
                occurrence: Occurrence::Overflow {
                    kind: kind.clone(),
                    first_seq,
                },
                body: serde_json::json!({ "kind": kind }),
                coalesce_state: false,
                hold: None,
                ..arrival
            };
            let overflow_key = overflow.occurrence.key(config);
            let seq = self.insert(overflow, overflow_key, EntryState::Pending, None);
            self.keys.insert((mission, key), seq);
            return Accepted::Overflow(seq);
        }
        let coalesce = arrival.coalesce_state.then(|| "state".to_owned());
        let seq = self.insert(arrival, key, EntryState::Pending, None);
        if let Some(e) = self.mailbox.get_mut(&seq) {
            e.coalesce = coalesce;
        }
        Accepted::New(seq)
    }

    fn insert(
        &mut self,
        arrival: Arrival,
        key: String,
        state: EntryState,
        held: Option<(String, ChildName)>,
    ) -> u64 {
        let seq = self.take_seq();
        let issuer = arrival.issuer.clone();
        let log_seq = match &arrival.occurrence {
            Occurrence::Log { seq, .. } | Occurrence::Moved { seq, .. } => Some(*seq),
            Occurrence::Child {
                change:
                    crate::mailbox::ChildChange::Paused { log_seq, .. }
                    | crate::mailbox::ChildChange::Resumed { log_seq, .. },
                ..
            } => Some(*log_seq),
            _ => None,
        };
        let (coalesce, held_by) = match held {
            Some((c, child)) => (Some(c), Some(child)),
            None => (None, None),
        };
        self.keys
            .insert((arrival.mission.clone(), key.clone()), seq);
        self.mailbox.insert(
            seq,
            Entry {
                seq,
                issuer,
                ready: seq,
                mission: arrival.mission,
                lane: arrival.occurrence.lane(),
                key,
                kind: arrival.occurrence.kind(),
                source: arrival.occurrence.source(),
                log_seq,
                subject: arrival.subject,
                body: arrival.body,
                occurrence: arrival.occurrence,
                coalesce,
                count: 1,
                first_at: arrival.at,
                last_at: arrival.at,
                state,
                held_by,
                attempts: 0,
                step: None,
                reason: None,
            },
        );
        seq
    }

    fn fold(&mut self, seq: u64, mission: &MissionId, key: String, body: Value, at: u64) {
        self.keys.insert((mission.clone(), key), seq);
        if let Some(e) = self.mailbox.get_mut(&seq) {
            e.count = e.count.saturating_add(1);
            e.last_at = e.last_at.max(at);
            if !body.is_null() {
                e.body = body;
            }
        }
    }

    /// The entry the next step of `mission` consumes: the lowest `ready` on the control
    /// lane, else (unless paused) the lowest `ready` on the normal lane. An ended
    /// mission takes only its re-open.
    #[must_use]
    pub fn next_entry(&self, mission: &MissionId, config: &Config) -> Option<&Entry> {
        let record = self.missions.get(mission)?;
        let pending = |lane: Option<Lane>| {
            self.mailbox
                .values()
                .filter(|e| {
                    &e.mission == mission
                        && e.state == EntryState::Pending
                        && lane.is_none_or(|l| e.lane == l)
                })
                .min_by_key(|e| e.ready)
        };
        if record.status == Status::Ended {
            return self
                .mailbox
                .values()
                .filter(|e| {
                    &e.mission == mission
                        && e.state == EntryState::Pending
                        && matches!(
                            e.occurrence,
                            Occurrence::Control {
                                command: crate::mailbox::Control::Reopened,
                                ..
                            }
                        )
                })
                .min_by_key(|e| e.ready);
        }
        let paused = record.status == Status::Paused;
        if !config.on(Rule::ControlFirst) {
            return if paused {
                pending(Some(Lane::Control))
            } else {
                pending(None)
            };
        }
        pending(Some(Lane::Control)).or_else(|| {
            if paused {
                None
            } else {
                pending(Some(Lane::Normal))
            }
        })
    }

    /// Whether any row of `mission` is `unknown` and refuses `intent`.
    #[must_use]
    pub fn unknown_blocks(
        &self,
        mission: &MissionId,
        intent: &crate::effects::Intent,
        config: &Config,
    ) -> bool {
        self.effects.values().any(|row| {
            &row.mission == mission
                && row.state == EffectState::Unknown
                && crate::effects::blocked_by_unknown(intent, row, config)
                && (config.on(Rule::UnknownHoldsUntilResolved)
                    || self.decisions.values().any(|d| {
                        d.state == DecisionState::Open && d.about == row.key.address(mission)
                    }))
        })
    }

    /// Children of `mission` that keep it from ending.
    pub fn live_children(&self, mission: &MissionId) -> impl Iterator<Item = &ChildRow> {
        self.children
            .values()
            .filter(move |row| &row.mission == mission && row.status.live())
    }
}
