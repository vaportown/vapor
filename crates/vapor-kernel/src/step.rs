//! The step: one mailbox entry and the mission's state in; a new state and a list of
//! effects out, committed in one transaction with the consumed entry, one step row,
//! and the effect rows.
//!
//! [`prepare`] is everything that can take time and reads only: it picks the entry,
//! builds the input, runs the kernel's built-ins and the handlers, and fixes the
//! effect keys. [`commit`] is the transaction: it requires the mission's revision
//! unchanged, plans or refuses each effect, carries out local ones, and writes.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::decisions::{Ask, Asker, Decision, DecisionKind, DecisionState, Stage};
use crate::effects::{
    ChildSpec, Class, Command, EffectRow, EffectState, Intent, Origin, Outcome, Reason, Restart,
    StopMode,
};
use crate::grants::Act;
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId, OnceKey};
use crate::mailbox::{
    Arrival, ChildChange, Control, DecisionEvent, EffectResult, Entry, EntryState, Occurrence,
};
use crate::tables::{
    ChildKind, ChildRow, ChildStatus, PauseReason, Status, StepOutcome, StepRow, Tables,
};
use crate::{Config, Rule};

/// The vocabulary major this crate speaks.
pub const VOCABULARY: u32 = 1;
/// Effects per step, all classes.
pub const MAX_EFFECTS: usize = 32;
/// Effects per step of class `outside` or `model`.
pub const MAX_OUTSIDE: usize = 8;
/// Aborted attempts on one entry before it is dropped and the mission pauses.
pub const MAX_ATTEMPTS: u32 = 3;
/// Seconds after the end begins when children not observed gone get a `now` stop.
pub const END_STOP_NOW_SECS: u64 = 60;
/// Seconds after the end begins when the children left are handed to root.
pub const END_HANDOVER_SECS: u64 = 120;
/// Kernel timer keys of the end.
pub const TIMER_STOP_NOW: &str = "kernel.end.stop-now";
pub const TIMER_HANDOVER: &str = "kernel.end.handover";

/// A child as a step sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildView {
    pub name: ChildName,
    pub child: Option<ChildRef>,
    pub kind: ChildKind,
    pub status: ChildStatus,
    pub generation: u32,
    pub restarts: u32,
}

/// The fixed projection of a mission that a step sees. No clock is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionView {
    pub id: MissionId,
    pub kept: bool,
    pub status: Status,
    pub revision: u64,
    pub step: u64,
    pub definition: String,
    pub children: Vec<ChildView>,
    pub open_decisions: Vec<DecisionId>,
    pub state: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryView {
    pub kind: String,
    pub key: String,
    pub subject: String,
    pub count: u64,
    pub first_at: u64,
    pub last_at: u64,
    pub body: Value,
}

/// `StepInput`, vocabulary 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepInput {
    pub vocabulary: u32,
    pub mission: MissionView,
    pub entry: EntryView,
}

impl StepInput {
    /// Looks up a `$` reference: a path from `entry.`, `state.`, or `mission.`. A path
    /// lookup only, never an expression.
    #[must_use]
    pub fn resolve(&self, path: &str) -> Option<Value> {
        let mut parts = path.split('.');
        let root = match parts.next()? {
            "entry" => serde_json::to_value(&self.entry).ok()?,
            "mission" => serde_json::to_value(&self.mission).ok()?,
            "state" => self.mission.state.clone(),
            _ => return None,
        };
        let mut at = &root;
        for part in parts {
            at = at.get(part)?;
        }
        (!at.is_null()).then(|| at.clone())
    }
}

/// An effect a handler asks for. `intent` is an error when one of its `$` references
/// named no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposed {
    pub intent: Result<Intent, Unresolved>,
    pub once: Option<OnceKey>,
    pub notify: bool,
    pub origin: Origin,
}

impl Proposed {
    #[must_use]
    pub fn new(intent: Intent, origin: Origin) -> Self {
        Self {
            intent: Ok(intent),
            once: None,
            notify: false,
            origin,
        }
    }

    #[must_use]
    pub fn once(mut self, key: OnceKey) -> Self {
        self.once = Some(key);
        self
    }
}

/// A reference that named no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unresolved {
    pub command: Command,
    pub path: String,
}

/// What the rules, the program, and the manager produced (stages 2 to 4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandlerOutput {
    pub state: Option<Value>,
    pub effects: Vec<Proposed>,
    pub note: String,
    pub handler: String,
}

/// The seam for stages 2 to 4: the rule interpreter, the program worker, and the
/// manager arrive in later slices.
pub trait Handlers {
    fn handle(&self, input: &StepInput) -> HandlerOutput;
}

/// No handlers: only the kernel's built-ins act.
pub struct NoHandlers;

impl Handlers for NoHandlers {
    fn handle(&self, _: &StepInput) -> HandlerOutput {
        HandlerOutput {
            handler: "none".to_owned(),
            ..HandlerOutput::default()
        }
    }
}

/// The seam for local effects whose tables arrive with later slices (`notify`,
/// `event.emit`, `record.write`, `definition.change`, `mission.send`).
pub trait LocalSink {
    fn carry_out(
        &mut self,
        mission: &MissionId,
        key: EffectKey,
        intent: &Intent,
    ) -> Result<Value, String>;
}

/// Records them as done; the row is the record in this slice.
pub struct RecordOnly;

impl LocalSink for RecordOnly {
    fn carry_out(&mut self, _: &MissionId, _: EffectKey, _: &Intent) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

/// What the built-ins decided about the mission's status.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatusChange {
    Pause(PauseReason),
    Resume,
    BeginEnd(Outcome),
    Reopen,
}

/// The kernel's built-ins for one entry (stage 1).
#[derive(Debug, Clone, Default)]
struct Builtin {
    rows: Vec<ChildRow>,
    effects: Vec<(Proposed, Option<ChildName>)>,
    asks: Vec<(Ask, ChildName)>,
    status: Option<StatusChange>,
    release_for: Option<ChildName>,
    handover: bool,
    restart_planned: bool,
}

/// A step computed outside the transaction.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub mission: MissionId,
    pub entry_seq: u64,
    pub revision: u64,
    pub claim: u64,
    pub step: u64,
    pub input: StepInput,
    pub output: HandlerOutput,
    /// Every effect, kernel ones first, each with its key.
    pub effects: Vec<(EffectKey, Proposed)>,
    /// Each effect's argument digest, for the re-run check.
    pub digests: Vec<String>,
    builtin: Builtin,
    abort: Option<String>,
}

/// What a commit did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    Step(u64),
    /// The step could not be computed; its entry stays pending (or is dropped at the
    /// third attempt) and nothing else changed.
    Aborted(String),
    /// The mission changed since `prepare`; compute it again.
    Stale,
}

/// Builds the input and computes the step without writing anything.
#[must_use]
pub fn prepare(
    tables: &Tables,
    mission: &MissionId,
    handlers: &dyn Handlers,
    config: &Config,
) -> Option<Prepared> {
    let record = tables.missions.get(mission)?;
    if mission.is_root() {
        return None;
    }
    let entry = tables.next_entry(mission, config)?.clone();
    let input = StepInput {
        vocabulary: VOCABULARY,
        mission: view(tables, mission)?,
        entry: EntryView {
            kind: entry.kind.clone(),
            key: entry.key.clone(),
            subject: entry.subject.clone(),
            count: entry.count,
            first_at: entry.first_at,
            last_at: entry.last_at,
            body: entry.body.clone(),
        },
    };
    let step = record.step.saturating_add(1);
    let builtin = builtins(tables, record, &entry, config);
    let output = handlers.handle(&input);
    let mut effects = Vec::new();
    for (proposed, _) in &builtin.effects {
        effects.push(proposed.clone());
    }
    effects.extend(output.effects.iter().cloned());
    let keyed: Vec<(EffectKey, Proposed)> = effects
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            (
                EffectKey {
                    claim: record.claim,
                    step,
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                },
                p,
            )
        })
        .collect();
    let outside = keyed
        .iter()
        .filter(|(_, p)| {
            p.intent
                .as_ref()
                .is_ok_and(|i| i.command().class() != Class::Local)
        })
        .count();
    let abort = if keyed.len() > MAX_EFFECTS || outside > MAX_OUTSIDE {
        Some("step_limit".to_owned())
    } else if !config.on(Rule::ReferenceFailsOneEffect)
        && keyed.iter().any(|(_, p)| p.intent.is_err())
    {
        Some("reference".to_owned())
    } else {
        None
    };
    let digests = keyed
        .iter()
        .map(|(_, p)| match &p.intent {
            Ok(i) => i.digest(),
            Err(u) => format!("unresolved:{}:{}", u.command.name(), u.path),
        })
        .collect();
    Some(Prepared {
        mission: mission.clone(),
        entry_seq: entry.seq,
        revision: record.revision,
        claim: record.claim,
        step,
        input,
        output,
        effects: keyed,
        digests,
        builtin,
        abort,
    })
}

fn view(tables: &Tables, mission: &MissionId) -> Option<MissionView> {
    let record = tables.missions.get(mission)?;
    Some(MissionView {
        id: record.id.clone(),
        kept: record.kept,
        status: record.status,
        revision: record.revision,
        step: record.step,
        definition: record.definition_hash.clone(),
        children: tables
            .children
            .values()
            .filter(|r| &r.mission == mission)
            .map(|r| ChildView {
                name: r.name.clone(),
                child: r.child.clone(),
                kind: r.kind,
                status: r.status,
                generation: r.generation,
                restarts: r.restarts,
            })
            .collect(),
        open_decisions: tables
            .decisions
            .values()
            .filter(|d| &d.concerns == mission && d.state == DecisionState::Open)
            .map(|d| d.id.clone())
            .collect(),
        state: Value::Object(record.state.clone()),
    })
}

fn child_name_of(entry: &Entry) -> Option<ChildName> {
    match &entry.occurrence {
        Occurrence::Child { name, .. } => Some(name.clone()),
        _ => entry
            .body
            .get("child_name")
            .and_then(Value::as_str)
            .and_then(|n| ChildName::parse(n).ok()),
    }
}

/// Whether supervision may restart this child now.
fn may_restart(
    tables: &Tables,
    row: &ChildRow,
    status: Status,
    ignore_limit: bool,
    config: &Config,
) -> bool {
    let start_unknown = row.start_fx.is_some_and(|key| {
        tables
            .effects
            .get(&(row.mission.clone(), key))
            .is_some_and(|fx| fx.state == EffectState::Unknown)
    });
    row.kind == ChildKind::Session
        && row.restart == Restart::Transient
        && (ignore_limit || row.restarts < row.max_restarts || !config.on(Rule::RestartLimit))
        && (!start_unknown || !config.on(Rule::NoRestartOnUnknown))
        && (status == Status::Active
            || (status == Status::Ending && !config.on(Rule::NoStartWhileEnding)))
}

fn restart(builtin: &mut Builtin, mut row: ChildRow) {
    let intent = Intent::SessionStart {
        child: ChildSpec {
            name: row.name.clone(),
            restart: row.restart,
            max_restarts: row.max_restarts,
            window_secs: row.window_secs,
        },
        prompt: row.prompt.clone(),
        continues: row.child.clone(),
        generation: row.generation.saturating_add(1),
    };
    row.restarts = row.restarts.saturating_add(1);
    row.generation = row.generation.saturating_add(1);
    row.status = ChildStatus::Starting;
    builtin.effects.push((
        Proposed::new(intent, Origin::Kernel),
        Some(row.name.clone()),
    ));
    builtin.rows.push(row);
    builtin.restart_planned = true;
}

fn builtins(
    tables: &Tables,
    record: &crate::tables::MissionRecord,
    entry: &Entry,
    config: &Config,
) -> Builtin {
    let mut b = Builtin::default();
    let mission = &record.id;
    let row_of = |name: &ChildName| {
        tables
            .children
            .get(&(mission.clone(), name.clone()))
            .cloned()
    };
    match &entry.occurrence {
        Occurrence::Child { name, change } => {
            let Some(mut row) = row_of(name) else {
                return b;
            };
            match change {
                ChildChange::Started { generation } if *generation == row.generation => {
                    if let Some(child) = entry
                        .body
                        .get("child")
                        .and_then(Value::as_str)
                        .and_then(|c| ChildRef::parse(c).ok())
                    {
                        row.child = Some(child);
                    }
                    if row.status == ChildStatus::Starting || row.status == ChildStatus::Lost {
                        row.status = ChildStatus::Running;
                    }
                    b.rows.push(row);
                }
                ChildChange::Paused { generation, .. } if *generation == row.generation => {
                    if row.status == ChildStatus::Running {
                        row.status = ChildStatus::Paused;
                        b.rows.push(row);
                    }
                }
                ChildChange::Resumed { generation, .. } if *generation == row.generation => {
                    if matches!(row.status, ChildStatus::Paused | ChildStatus::Lost) {
                        row.status = ChildStatus::Running;
                        b.rows.push(row);
                    }
                }
                ChildChange::Lost { generation }
                    if *generation == row.generation && row.status.live() =>
                {
                    let gone = entry.body.get("gone").and_then(Value::as_bool) == Some(true);
                    let may = may_restart(tables, &row, record.status, false, config);
                    // Restart only once the old process is observed gone; a lost
                    // child that is not restarted stays lost until it is.
                    let restart_now = may && (gone || !config.on(Rule::LostNeedsObservation));
                    let exit_now = gone || !config.on(Rule::LostStaysLost);
                    if restart_now {
                        restart(&mut b, row);
                    } else if exit_now {
                        row.status = ChildStatus::Exited;
                        row.exit_reason = Some(Outcome::Failed);
                        b.rows.push(row);
                    } else {
                        row.status = ChildStatus::Lost;
                        if record.status == Status::Active {
                            b.asks.push((
                                Ask::supervision(
                                    format!("{}#child={}", mission.address(), row.name),
                                    &[
                                        ("fence_and_restart", false),
                                        ("leave_stopped", true),
                                        ("pause_mission", true),
                                    ],
                                    "leave_stopped",
                                    entry.last_at,
                                ),
                                row.name.clone(),
                            ));
                        }
                        b.rows.push(row);
                    }
                }
                ChildChange::Exited { generation }
                    if *generation == row.generation && row.status.live() =>
                {
                    let reason = match entry.body.get("reason").and_then(Value::as_str) {
                        Some("finished") => Outcome::Finished,
                        Some("stopped") => Outcome::Stopped,
                        _ => Outcome::Failed,
                    };
                    b.release_for = Some(row.name.clone());
                    if reason == Outcome::Failed
                        && may_restart(tables, &row, record.status, false, config)
                    {
                        restart(&mut b, row);
                    } else {
                        if reason == Outcome::Failed
                            && row.restart == Restart::Transient
                            && record.status == Status::Active
                            && row.restarts >= row.max_restarts
                        {
                            b.asks.push((
                                Ask::supervision(
                                    format!("{}#child={}", mission.address(), row.name),
                                    &[
                                        ("restart_once", false),
                                        ("leave_stopped", true),
                                        ("pause_mission", true),
                                    ],
                                    "leave_stopped",
                                    entry.last_at,
                                ),
                                row.name.clone(),
                            ));
                        }
                        row.status = ChildStatus::Exited;
                        row.exit_reason = Some(reason);
                        b.rows.push(row);
                    }
                }
                _ => {}
            }
        }
        Occurrence::Timer { key, .. }
            if key == TIMER_STOP_NOW && record.status == Status::Ending =>
        {
            for row in tables.live_children(mission) {
                if let (ChildKind::Session, Some(child)) = (row.kind, &row.child) {
                    b.effects.push((
                        Proposed::new(
                            Intent::SessionStop {
                                session: child.clone(),
                                mode: StopMode::Now,
                            },
                            Origin::Kernel,
                        ),
                        None,
                    ));
                }
            }
        }
        Occurrence::Timer { key, .. }
            if key == TIMER_HANDOVER && record.status == Status::Ending =>
        {
            b.handover = true;
        }
        Occurrence::Decision {
            id,
            event: DecisionEvent::Answered,
        } => {
            let Some(d) = tables.decisions.get(id) else {
                return b;
            };
            let Some(name) = child_name_of(entry) else {
                if d.kind == DecisionKind::Supervision
                    && d.answer
                        .as_ref()
                        .is_some_and(|a| a.choice == "pause_mission")
                {
                    b.status = Some(StatusChange::Pause(PauseReason::Supervision));
                }
                return b;
            };
            let choice = d.answer.as_ref().map(|a| a.choice.as_str());
            if let Some(row) = row_of(&name) {
                match choice {
                    Some("fence_and_restart") if row.status == ChildStatus::Lost => {
                        if may_restart(tables, &row, record.status, true, config) {
                            restart(&mut b, row);
                        }
                    }
                    Some("restart_once") if row.status == ChildStatus::Exited => {
                        if may_restart(tables, &row, record.status, true, config) {
                            restart(&mut b, row);
                        }
                    }
                    Some("pause_mission") => {
                        b.status = Some(StatusChange::Pause(PauseReason::Supervision));
                    }
                    _ => {}
                }
            }
        }
        Occurrence::Effect {
            key,
            result: EffectResult::Failed,
        } => {
            let started_by = tables.children.values().find(|r| {
                &r.mission == mission
                    && r.start_fx == Some(*key)
                    && r.status == ChildStatus::Starting
            });
            if let Some(row) = started_by {
                let mut row = row.clone();
                row.status = ChildStatus::Exited;
                row.exit_reason = Some(Outcome::Failed);
                b.release_for = Some(row.name.clone());
                b.rows.push(row);
            }
        }
        Occurrence::Control { command, .. } => {
            b.status = match command {
                Control::Paused if record.status == Status::Active => {
                    Some(StatusChange::Pause(PauseReason::Person))
                }
                Control::Resumed if record.status == Status::Paused => Some(StatusChange::Resume),
                Control::Ending if matches!(record.status, Status::Active | Status::Paused) => {
                    Some(StatusChange::BeginEnd(Outcome::Stopped))
                }
                Control::Reopened if record.status == Status::Ended => Some(StatusChange::Reopen),
                _ => None,
            };
        }
        Occurrence::Command { .. } => {
            if let Some(intent) = entry
                .body
                .get("intent")
                .and_then(|v| serde_json::from_value::<Intent>(v.clone()).ok())
            {
                b.effects
                    .push((Proposed::new(intent, Origin::Person), None));
            }
        }
        _ => {}
    }
    b
}

/// Commits a prepared step: the one write transaction of a step.
pub fn commit(
    tables: &mut Tables,
    prepared: Prepared,
    sink: &mut dyn LocalSink,
    config: &Config,
) -> Committed {
    let mission = prepared.mission.clone();
    let Some(record) = tables.missions.get(&mission) else {
        return Committed::Stale;
    };
    let entry_pending = tables
        .mailbox
        .get(&prepared.entry_seq)
        .is_some_and(|e| e.state == EntryState::Pending);
    if record.revision != prepared.revision || !entry_pending {
        return Committed::Stale;
    }
    if let Some(reason) = prepared.abort {
        return abort(
            tables,
            &prepared.mission,
            prepared.entry_seq,
            &reason,
            config,
        );
    }
    let at = prepared.input.entry.last_at;
    let definition = record.definition_hash.clone();
    let revision_before = record.revision;
    let builtin = prepared.builtin;

    // Stage 1: the built-ins' changes to children and status.
    for row in &builtin.rows {
        tables
            .children
            .insert((row.mission.clone(), row.name.clone()), row.clone());
    }
    let mut status = record.status;
    let mut extra = Vec::new();
    match &builtin.status {
        Some(StatusChange::Pause(reason)) => {
            status = Status::Paused;
            set_pause(tables, &mission, Some(*reason));
        }
        Some(StatusChange::Resume) => {
            status = Status::Active;
            set_pause(tables, &mission, None);
        }
        Some(StatusChange::Reopen) => status = Status::Active,
        Some(StatusChange::BeginEnd(outcome)) => {
            extra = begin_end(config, tables, &mission, *outcome, at, prepared.step);
            status = Status::Ending;
        }
        None => {}
    }
    if let Some(r) = tables.missions.get_mut(&mission) {
        r.status = status;
    }
    for (ask, name) in &builtin.asks {
        let about = ask.about.clone();
        let id = DecisionId::from_request(&format!("{about}@{}", prepared.step));
        let mut d = Decision::open(
            id.clone(),
            MissionId::root(),
            mission.clone(),
            Asker::Kernel,
            ask.clone(),
            &crate::grants::GrantSet::default(),
        );
        d.about = format!("{}#child={name}", mission.address());
        tables.decisions.insert(id, d);
    }

    // The ephemeral built-in: no live child, no restart, no open supervision.
    let left = matches!(prepared.input.entry.kind.as_str(), "child.left");
    let ends_ephemeral = config.on(Rule::EphemeralEnds)
        && ephemeral_done(tables, &mission, builtin.restart_planned, left);

    // Effects, kernel ones first.
    let mut keys = Vec::new();
    let restart_names: Vec<Option<ChildName>> =
        builtin.effects.iter().map(|(_, n)| n.clone()).collect();
    let mut ctx = Ctx {
        mission: &mission,
        at,
        finish: None,
        sink,
        config,
    };
    for (i, (key, proposed)) in prepared.effects.into_iter().enumerate() {
        keys.push(key);
        let restarted = restart_names.get(i).cloned().flatten();
        let row = plan_one(tables, &mut ctx, key, proposed, ends_ephemeral, restarted);
        tables.effects.insert((mission.clone(), key), row);
    }
    if let Some(outcome) = ctx.finish {
        let status_now = tables.missions.get(&mission).map(|r| r.status);
        if status_now == Some(Status::Active) || status_now == Some(Status::Paused) {
            extra.extend(begin_end(
                config,
                tables,
                &mission,
                outcome,
                at,
                prepared.step,
            ));
        }
    }
    for proposed in extra {
        let key = EffectKey {
            claim: prepared.claim,
            step: prepared.step,
            index: u32::try_from(keys.len()).unwrap_or(u32::MAX),
        };
        keys.push(key);
        let row = plan_one(tables, &mut ctx, key, proposed, false, None);
        tables.effects.insert((mission.clone(), key), row);
    }
    let ends_ephemeral = ends_ephemeral
        || (config.on(Rule::EphemeralEnds) && ephemeral_done(tables, &mission, false, left));

    // State from the handlers.
    if let Some(Value::Object(state)) = prepared.output.state
        && let Some(r) = tables.missions.get_mut(&mission)
    {
        r.state = state;
    }

    // The end, when nothing live remains, or at the handover.
    let status_now = tables.missions.get(&mission).map(|r| r.status);
    if ends_ephemeral {
        let last = builtin
            .rows
            .iter()
            .filter_map(|r| r.exit_reason)
            .next_back()
            .or_else(|| {
                tables
                    .children
                    .values()
                    .filter(|r| r.mission == mission)
                    .filter_map(|r| r.exit_reason)
                    .next_back()
            })
            .unwrap_or(Outcome::Finished);
        end(tables, &mission, last, config);
    } else if status_now == Some(Status::Ending) {
        if tables.live_children(&mission).next().is_none() {
            let outcome = tables
                .missions
                .get(&mission)
                .and_then(|r| r.ending_outcome)
                .unwrap_or(Outcome::Stopped);
            end(tables, &mission, outcome, config);
        } else if builtin.handover {
            if config.on(Rule::HandToRootAtTimeout) {
                hand_to_root(tables, &mission, at, prepared.step);
            }
            let outcome = tables
                .missions
                .get(&mission)
                .and_then(|r| r.ending_outcome)
                .unwrap_or(Outcome::Stopped);
            end(tables, &mission, outcome, config);
        }
    }

    // The entry, held entries it releases, the record, and the step row.
    if let Some(e) = tables.mailbox.get_mut(&prepared.entry_seq) {
        e.state = EntryState::Done;
        e.step = Some(prepared.step);
    }
    if let Some(name) = builtin.release_for {
        let held: Vec<u64> = tables
            .mailbox
            .values()
            .filter(|e| {
                e.mission == mission
                    && e.state == EntryState::Held
                    && e.held_by.as_ref() == Some(&name)
            })
            .map(|e| e.seq)
            .collect();
        for seq in held {
            let ready = tables.next_seq;
            tables.next_seq = tables.next_seq.saturating_add(1);
            if let Some(e) = tables.mailbox.get_mut(&seq) {
                e.state = if tables
                    .missions
                    .get(&mission)
                    .is_some_and(|r| r.status == Status::Ended)
                {
                    EntryState::Dropped
                } else {
                    EntryState::Pending
                };
                e.ready = ready;
                e.reason = Some("released".to_owned());
            }
        }
    }
    let Some(r) = tables.missions.get_mut(&mission) else {
        return Committed::Stale;
    };
    r.revision = r.revision.saturating_add(1);
    r.step = prepared.step;
    let revision_after = r.revision;
    tables.steps.insert(
        (mission.clone(), prepared.claim, prepared.step),
        StepRow {
            mission,
            claim: prepared.claim,
            step: Some(prepared.step),
            entry: prepared.entry_seq,
            entry_key: prepared.input.entry.key,
            definition,
            revision_before,
            revision_after,
            handler: prepared.output.handler,
            outcome: StepOutcome::Committed,
            reason: None,
            effects: keys,
        },
    );
    Committed::Step(prepared.step)
}

fn set_pause(tables: &mut Tables, mission: &MissionId, reason: Option<PauseReason>) {
    if let Some(r) = tables.missions.get_mut(mission) {
        r.pause_reason = reason;
    }
}

fn abort(
    tables: &mut Tables,
    mission: &MissionId,
    seq: u64,
    reason: &str,
    config: &Config,
) -> Committed {
    let Some(record) = tables.missions.get(mission) else {
        return Committed::Stale;
    };
    let definition = record.definition_hash.clone();
    let revision = record.revision;
    let claim = record.claim;
    let mut attempts = 0;
    let mut key = String::new();
    if let Some(e) = tables.mailbox.get_mut(&seq) {
        e.attempts = e.attempts.saturating_add(1);
        attempts = e.attempts;
        key.clone_from(&e.key);
        if attempts >= MAX_ATTEMPTS {
            e.state = EntryState::Dropped;
            e.reason = Some("step_failed".to_owned());
        }
    }
    tables.aborts.push(StepRow {
        mission: mission.clone(),
        claim,
        step: None,
        entry: seq,
        entry_key: key,
        definition,
        revision_before: revision,
        revision_after: revision,
        handler: "kernel".to_owned(),
        outcome: StepOutcome::Aborted,
        reason: Some(reason.to_owned()),
        effects: Vec::new(),
    });
    if attempts >= MAX_ATTEMPTS
        && let Some(r) = tables.missions.get_mut(mission)
        && r.status == Status::Active
    {
        r.status = Status::Paused;
        r.pause_reason = Some(if reason == "step_limit" {
            PauseReason::StepLimit
        } else {
            PauseReason::ProgramFailed
        });
        r.revision = r.revision.saturating_add(1);
        let about = mission.address();
        let id = DecisionId::from_request(&format!("{about}#entry={seq}"));
        let d = Decision::open(
            id.clone(),
            MissionId::root(),
            mission.clone(),
            Asker::Kernel,
            Ask::supervision(
                about,
                &[("retry", false), ("skip_entry", true), ("end", false)],
                "skip_entry",
                0,
            ),
            &crate::grants::GrantSet::default(),
        );
        tables.decisions.insert(id, d);
    }
    let _ = config;
    Committed::Aborted(reason.to_owned())
}

fn ephemeral_done(tables: &Tables, mission: &MissionId, restart_planned: bool, left: bool) -> bool {
    let Some(record) = tables.missions.get(mission) else {
        return false;
    };
    let mut rows = tables
        .children
        .values()
        .filter(|r| &r.mission == mission)
        .peekable();
    !record.kept
        && record.status == Status::Active
        && (rows.peek().is_some() || left)
        && !rows.any(|r| r.status.live())
        && !restart_planned
        && !tables.decisions.values().any(|d| {
            &d.concerns == mission
                && d.kind == DecisionKind::Supervision
                && d.state == DecisionState::Open
                && d.about.contains("#child=")
        })
}

/// What every effect of one step shares while the step's transaction runs.
struct Ctx<'a> {
    mission: &'a MissionId,
    at: u64,
    /// A `mission.finish` carried out in this step.
    finish: Option<Outcome>,
    sink: &'a mut dyn LocalSink,
    config: &'a Config,
}

/// Plans one effect: refuses it as a `failed` row, writes it `planned`, or, for a
/// local effect, carries it out and writes `ok` or `failed`.
#[allow(clippy::too_many_arguments)]
fn plan_one(
    tables: &mut Tables,
    ctx: &mut Ctx<'_>,
    key: EffectKey,
    proposed: Proposed,
    ends_ephemeral: bool,
    restarted: Option<ChildName>,
) -> EffectRow {
    let mission = ctx.mission;
    let config = ctx.config;
    let intent = match &proposed.intent {
        Ok(intent) => intent.clone(),
        Err(unresolved) => {
            let intent = Intent::Other {
                command: unresolved.command,
                args: json!({ "unresolved": unresolved.path }),
                subject: None,
            };
            return row(
                mission,
                key,
                intent,
                &proposed,
                EffectState::Failed,
                Some(Reason::Reference),
                config,
            );
        }
    };
    let command = intent.command();
    let status = tables
        .missions
        .get(mission)
        .map_or(Status::Ended, |r| r.status);
    let refuse = |reason| Some(reason);
    let mut refusal = None;
    if config.on(Rule::OnceClaimedOnStart) {
        // Claims come later; a refusal never uses up the key.
    } else if let Some(once) = &proposed.once
        && !tables.once.contains_key(&(mission.clone(), once.clone()))
    {
        tables.once.insert((mission.clone(), once.clone()), key);
    }
    let held = tables
        .missions
        .get(mission)
        .map(|r| r.held.clone())
        .unwrap_or_default();
    let kernel_exempt = proposed.origin == Origin::Kernel && command != Command::SessionStart;
    if proposed.origin != Origin::Person
        && !kernel_exempt
        && !command.own_mission_always()
        && command != Command::DecisionAnswer
        && !held.permits(&Act {
            command: command.name(),
            target: &intent.target(),
            harness: None,
        })
    {
        refusal = refuse(Reason::Grant);
    } else if command.start_bearing() && ends_ephemeral && proposed.origin != Origin::Kernel {
        refusal = refuse(Reason::EphemeralDone);
    } else if command.start_bearing() && status != Status::Active {
        let ending_ok = status == Status::Ending && !config.on(Rule::NoStartWhileEnding);
        if !ending_ok {
            refusal = refuse(if status == Status::Paused {
                Reason::Paused
            } else {
                Reason::Ending
            });
        }
    } else if let Intent::SessionStart { child, .. } = &intent
        && restarted.is_none()
        && tables
            .children
            .get(&(mission.clone(), child.name.clone()))
            .is_some_and(|r| r.status.live())
    {
        refusal = refuse(Reason::Invalid);
    }
    if refusal.is_none()
        && command.class() != Class::Local
        && tables.unknown_blocks(mission, &intent, config)
    {
        refusal = refuse(Reason::UnknownPending);
    }
    let claimed_by = proposed
        .once
        .as_ref()
        .and_then(|o| tables.once.get(&(mission.clone(), o.clone())))
        .copied()
        .filter(|first| *first != key);
    if refusal.is_none()
        && let Some(first) = claimed_by
    {
        let mut r = row(
            mission,
            key,
            intent,
            &proposed,
            EffectState::Failed,
            Some(Reason::Duplicate),
            config,
        );
        r.result = Some(json!({ "first": first.to_string() }));
        return r;
    }
    if let Some(reason) = refusal {
        if let (Some(name), Intent::SessionStart { .. }) = (&restarted, &intent)
            && let Some(child) = tables.children.get_mut(&(mission.clone(), name.clone()))
        {
            // A refused restart leaves the child exited.
            child.status = ChildStatus::Exited;
            child.exit_reason = Some(Outcome::Failed);
        }
        return row(
            mission,
            key,
            intent,
            &proposed,
            EffectState::Failed,
            Some(reason),
            config,
        );
    }
    if command.class() != Class::Local {
        if let Intent::SessionStart {
            child,
            prompt,
            generation,
            ..
        } = &intent
        {
            let existing = tables
                .children
                .get(&(mission.clone(), child.name.clone()))
                .cloned();
            let mut c = existing.unwrap_or(ChildRow {
                mission: mission.clone(),
                name: child.name.clone(),
                child: None,
                kind: ChildKind::Session,
                restart: child.restart,
                max_restarts: child.max_restarts.min(10),
                window_secs: child.window_secs,
                restarts: 0,
                window_start: 0,
                generation: 0,
                status: ChildStatus::Starting,
                exit_reason: None,
                start_fx: None,
                prompt: prompt.clone(),
            });
            if restarted.is_none() {
                c.generation = c.generation.saturating_add(1).max(*generation);
            }
            c.status = ChildStatus::Starting;
            c.exit_reason = None;
            c.start_fx = Some(key);
            tables
                .children
                .insert((mission.clone(), child.name.clone()), c);
        }
        if let Intent::SessionStop { session, .. } = &intent
            && let Some(c) = tables
                .children
                .values_mut()
                .find(|r| &r.mission == mission && r.child.as_ref() == Some(session))
            && matches!(
                c.status,
                ChildStatus::Running | ChildStatus::Paused | ChildStatus::Starting
            )
        {
            c.status = ChildStatus::Stopping;
        }
        return row(
            mission,
            key,
            intent,
            &proposed,
            EffectState::Planned,
            None,
            config,
        );
    }
    let result = carry_out_local(tables, ctx, key, &intent, &proposed.origin);
    match result {
        Ok(value) => {
            if let Some(once) = &proposed.once {
                tables
                    .once
                    .entry((mission.clone(), once.clone()))
                    .or_insert(key);
            }
            let mut r = row(
                mission,
                key,
                intent,
                &proposed,
                EffectState::Ok,
                None,
                config,
            );
            r.result = Some(value);
            r
        }
        Err(reason) => row(
            mission,
            key,
            intent,
            &proposed,
            EffectState::Failed,
            Some(reason),
            config,
        ),
    }
}

fn row(
    mission: &MissionId,
    key: EffectKey,
    intent: Intent,
    proposed: &Proposed,
    state: EffectState,
    reason: Option<Reason>,
    config: &Config,
) -> EffectRow {
    let command = intent.command();
    EffectRow {
        mission: mission.clone(),
        key,
        command,
        class: command.class(),
        digest: intent.digest(),
        subjects: intent.subjects(config),
        intent,
        origin: proposed.origin.clone(),
        once: proposed.once.clone(),
        state,
        reason,
        result: None,
        resolved_by: None,
        notify: proposed.notify,
    }
}

#[allow(clippy::too_many_arguments)]
fn carry_out_local(
    tables: &mut Tables,
    ctx: &mut Ctx<'_>,
    key: EffectKey,
    intent: &Intent,
    origin: &Origin,
) -> Result<Value, Reason> {
    let mission = ctx.mission;
    let config = ctx.config;
    match intent {
        Intent::StateSet { key: k, value } => {
            let r = tables.missions.get_mut(mission).ok_or(Reason::Invalid)?;
            r.state.insert(k.clone(), value.clone());
            Ok(Value::Null)
        }
        Intent::TimerSet { key: k, due } => {
            tables.timers.insert((mission.clone(), k.clone()), *due);
            Ok(Value::Null)
        }
        Intent::TimerCancel { key: k } => {
            tables.timers.remove(&(mission.clone(), k.clone()));
            Ok(Value::Null)
        }
        Intent::MissionFinish { outcome } => {
            if ctx.finish.is_some() {
                return Err(Reason::Named("ended".to_owned()));
            }
            let status = tables.missions.get(mission).map(|r| r.status);
            if !matches!(status, Some(Status::Active | Status::Paused)) {
                return Err(Reason::Named("ended".to_owned()));
            }
            ctx.finish = Some(*outcome);
            Ok(Value::Null)
        }
        Intent::MissionStart { name, grants, kept } => {
            let parent = tables.missions.get(mission).ok_or(Reason::Invalid)?;
            if !grants.within_parent(&parent.held) {
                return Err(Reason::Grant);
            }
            let id = child_mission_id(mission, key);
            tables
                .create_mission(
                    id.clone(),
                    mission.clone(),
                    *kept,
                    grants.clone(),
                    ctx.at,
                    config,
                )
                .ok_or(Reason::Invalid)?;
            tables.children.insert(
                (mission.clone(), name.clone()),
                ChildRow {
                    mission: mission.clone(),
                    name: name.clone(),
                    child: Some(ChildRef::of_mission(&id)),
                    kind: ChildKind::Mission,
                    restart: Restart::Temporary,
                    max_restarts: 0,
                    window_secs: 0,
                    restarts: 0,
                    window_start: 0,
                    // A name used before keeps counting; a generation is never reset.
                    generation: tables
                        .children
                        .get(&(mission.clone(), name.clone()))
                        .map_or(1, |old| old.generation.saturating_add(1)),
                    status: ChildStatus::Running,
                    exit_reason: None,
                    start_fx: Some(key),
                    prompt: crate::effects::PromptRef::FromMission,
                },
            );
            Ok(json!({ "mission": id.address() }))
        }
        Intent::DecisionAnswer { decision, choice } => {
            let stage = match origin {
                Origin::Rule(_) => Stage::Rules,
                Origin::Program => Stage::Program,
                Origin::Manager => Stage::Manager,
                Origin::Person | Origin::Kernel => Stage::Person,
            };
            let d = tables.decisions.get(decision).ok_or(Reason::Invalid)?;
            if &d.mission != mission {
                // Only the mission whose handlers answer it may answer from a step.
                return Err(Reason::Named("stage".to_owned()));
            }
            let own_question =
                d.kind == DecisionKind::Question && d.asked_by == Asker::Mission(mission.clone());
            let grants = tables.missions.get(mission).map(|r| r.held.clone());
            let answer_stage = if own_question { d.stage } else { stage };
            let grants = if own_question {
                let mut g = grants.unwrap_or_default();
                for grant in &mut g.0 {
                    grant.decide.insert(DecisionKind::Question);
                }
                Some(g)
            } else {
                grants
            };
            crate::txs::answer(
                tables,
                decision,
                answer_stage,
                choice,
                grants.as_ref(),
                ctx.at,
                config,
            )
            .map(|()| Value::Null)
            .map_err(|e| Reason::Named(format!("{e:?}").to_lowercase()))
        }
        other => ctx
            .sink
            .carry_out(mission, key, other)
            .map_err(Reason::Named),
    }
}

/// A child mission's id, derived from its parent and the effect that starts it, so a
/// re-run of the step names the same mission.
#[must_use]
pub fn child_mission_id(parent: &MissionId, key: EffectKey) -> MissionId {
    use sha2::{Digest, Sha256};
    const DIGITS: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let digest = Sha256::digest(key.address(parent).as_bytes());
    let mut id = String::from("m_");
    let mut bits: u32 = 0;
    let mut acc: u64 = 0;
    for byte in digest.iter() {
        acc = (acc << 8) | u64::from(*byte);
        bits += 8;
        while bits >= 5 && id.len() < 28 {
            bits -= 5;
            let idx = usize::try_from((acc >> bits) & 31).unwrap_or(0);
            id.push(char::from(*DIGITS.get(idx).unwrap_or(&b'0')));
        }
    }
    MissionId::parse(&id).unwrap_or_else(|_| MissionId::root())
}

/// Begins the end: status `ending`, `mission.ending` to every child mission, and the
/// two end timers. Returns a `turn_end` stop for every live session child, which the
/// step plans as kernel effects.
fn begin_end(
    config: &Config,
    tables: &mut Tables,
    mission: &MissionId,
    outcome: Outcome,
    at: u64,
    step: u64,
) -> Vec<Proposed> {
    let Some(r) = tables.missions.get_mut(mission) else {
        return Vec::new();
    };
    r.status = Status::Ending;
    r.ending_since = Some(at);
    r.ending_outcome = Some(outcome);
    tables.timers.insert(
        (mission.clone(), TIMER_STOP_NOW.to_owned()),
        at.saturating_add(END_STOP_NOW_SECS),
    );
    tables.timers.insert(
        (mission.clone(), TIMER_HANDOVER.to_owned()),
        at.saturating_add(END_HANDOVER_SECS),
    );
    let live: Vec<ChildRow> = tables.live_children(mission).cloned().collect();
    let mut stops = Vec::new();
    for row in live {
        match (row.kind, row.child.clone()) {
            (ChildKind::Session, Some(session)) => {
                stops.push(Proposed::new(
                    Intent::SessionStop {
                        session,
                        mode: StopMode::TurnEnd,
                    },
                    Origin::Kernel,
                ));
            }
            (ChildKind::Mission, Some(child)) => {
                if let Some(id) = child.mission() {
                    tables.accept(
                        Arrival {
                            mission: id,
                            occurrence: Occurrence::Control {
                                request: format!("end/{mission}/{step}"),
                                command: Control::Ending,
                            },
                            subject: mission.address(),
                            body: Value::Null,
                            at,
                            coalesce_state: false,
                            hold: None,
                        },
                        config,
                    );
                }
            }
            _ => {}
        }
    }
    stops
}

/// The mission becomes `ended`: its open Decisions are withdrawn, its waiting
/// entries dropped, and its timers removed, in the same transaction.
pub(crate) fn end(tables: &mut Tables, mission: &MissionId, outcome: Outcome, config: &Config) {
    if let Some(r) = tables.missions.get_mut(mission) {
        r.status = Status::Ended;
        r.outcome = Some(outcome);
    }
    if config.on(Rule::WithdrawOnEnd) {
        for d in tables.decisions.values_mut() {
            if d.withdrawn_by_end_of(mission) {
                d.state = DecisionState::Withdrawn;
            }
        }
    }
    for e in tables.mailbox.values_mut() {
        if &e.mission == mission && matches!(e.state, EntryState::Pending | EntryState::Held) {
            e.state = EntryState::Dropped;
            e.reason = Some("ended".to_owned());
        }
    }
    tables.timers.retain(|(m, _), _| m != mission);
}

/// At the end timeout every live child goes to root in one transaction, with one
/// `supervision` Decision each, which belongs to root.
fn hand_to_root(tables: &mut Tables, mission: &MissionId, at: u64, step: u64) {
    let live: Vec<ChildRow> = tables.live_children(mission).cloned().collect();
    let root = MissionId::root();
    let next_seq = tables.log.len() as u64 + 1;
    for row in live {
        tables
            .children
            .remove(&(row.mission.clone(), row.name.clone()));
        let name = ChildName::handed(mission, &row.name);
        if let Some(child) = &row.child {
            tables.stays.push(crate::tables::Stay {
                child: child.clone(),
                mission: root.clone(),
                name: name.clone(),
                from_seq: next_seq,
            });
            let id = DecisionId::from_request(&format!("{}#handed@{step}", child));
            let d = Decision::open(
                id.clone(),
                root.clone(),
                root.clone(),
                Asker::Kernel,
                Ask::supervision(
                    child.to_string(),
                    &[("stop_now", false), ("leave_running", true)],
                    "leave_running",
                    at,
                ),
                &crate::grants::GrantSet::default(),
            );
            tables.decisions.insert(id, d);
        }
        tables.children.insert(
            (root.clone(), name.clone()),
            ChildRow {
                mission: root.clone(),
                name,
                status: ChildStatus::Handed,
                ..row
            },
        );
    }
}
