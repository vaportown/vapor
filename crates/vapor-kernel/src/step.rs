// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The step: one mailbox entry and the mission's state in; a new state and a list of
//! effects out, committed in one transaction with the consumed entry, one step row,
//! and the effect rows.
//!
//! [`prepare`] is everything that can take time and reads only: it picks the entry,
//! builds the input, runs the kernel's built-ins and the handlers, and fixes the
//! effect keys. [`commit`] is the transaction: it writes only if the mission's
//! revision is the one the step was prepared against (every transaction that writes a
//! row a step reads raises it), plans or refuses each effect, carries out local ones,
//! and writes only the rows the step changed. A commit that finds the revision moved
//! writes nothing, and the caller prepares the step again.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::decisions::{Ask, Asker, Decision, DecisionKind, DecisionState, Stage, pass_to};
use crate::effects::{
    ChildSpec, Class, Command, EffectRow, EffectState, Intent, Origin, Outcome, Reason, Restart,
    StopMode,
};
use crate::grants::Act;
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId, OnceKey};
use crate::mailbox::{
    Arrival, ChildChange, Control, DecisionEvent, EffectResult, Entry, EntryState, Issuer,
    Occurrence, Source,
};
use crate::tables::{
    ChildKind, ChildRow, ChildStatus, Clock, PauseReason, Status, StepOutcome, StepRow, Tables,
    Timer,
};
use crate::{Config, Now, Rule};

/// The vocabulary major this crate speaks.
pub const VOCABULARY: u32 = 1;
/// Effects per step, all classes.
pub const MAX_EFFECTS: usize = 32;
/// Effects per step of class `outside` or `model`.
pub const MAX_OUTSIDE: usize = 8;
/// Aborted attempts on one entry before it is dropped and the mission pauses.
pub const MAX_ATTEMPTS: u32 = 3;
/// Awake seconds after the end begins when children not observed gone get a `now` stop.
pub const END_STOP_NOW_SECS: u64 = 60;
/// Awake seconds after the end begins when the children left are handed to root.
pub const END_HANDOVER_SECS: u64 = 120;
/// Awake seconds a lost child of an active mission waits to be observed gone before it
/// is handed to root.
pub const LOST_HANDOVER_SECS: u64 = 120;
/// Kernel timer keys of the end.
pub const TIMER_STOP_NOW: &str = "kernel.end.stop-now";
pub const TIMER_HANDOVER: &str = "kernel.end.handover";
/// Prefix of a lost child's hand-over timer, `kernel.lost/<name>/g<generation>`.
pub const TIMER_LOST: &str = "kernel.lost/";

/// Whether a kernel timer's key names child `name` (today, its lost hand-over).
#[must_use]
pub fn timer_about(key: &str, name: &ChildName) -> bool {
    key.strip_prefix(TIMER_LOST)
        .and_then(|rest| rest.rsplit_once("/g"))
        .is_some_and(|(n, _)| n == name.as_str())
}

/// A child as a step sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildView {
    pub name: ChildName,
    pub child: ChildRef,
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
/// named no value. It carries no authority: the kernel stamps that from the stage
/// that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub intent: Result<Intent, Unresolved>,
    pub once: Option<OnceKey>,
    pub notify: bool,
}

impl Request {
    #[must_use]
    pub fn new(intent: Intent) -> Self {
        Self {
            intent: Ok(intent),
            once: None,
            notify: false,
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

/// The handler stages. A handler can name only these, so nothing a handler
/// produces carries the person's or the kernel's authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handler {
    Rule(String),
    Program,
    Manager,
}

impl Handler {
    fn origin(&self) -> Origin {
        match self {
            Self::Rule(id) => Origin::Rule(id.clone()),
            Self::Program => Origin::Program,
            Self::Manager => Origin::Manager,
        }
    }
}

/// What the rules, the program, and the manager produced (stages 2 to 4), each
/// effect with the stage that asked for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandlerOutput {
    pub effects: Vec<(Handler, Request)>,
    pub handler: String,
    pub note: String,
    pub state: Option<Value>,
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

/// An effect with the authority the kernel stamped on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proposed {
    pub(crate) request: Request,
    pub(crate) origin: Origin,
}

impl Proposed {
    fn kernel(intent: Intent) -> Self {
        Self {
            request: Request::new(intent),
            origin: Origin::Kernel,
        }
    }
}

/// What the built-ins decided about the mission's status.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatusChange {
    Pause(PauseReason),
    Reopen,
    BeginEnd(Outcome),
    Resume,
}

/// A child row as the step read it and as it writes it.
#[derive(Debug, Clone)]
struct RowChange {
    before: ChildRow,
    after: ChildRow,
}

/// The kernel's built-ins for one entry (stage 1).
#[derive(Debug, Clone, Default)]
struct Builtin {
    rows: Vec<RowChange>,
    effects: Vec<(Proposed, Option<ChildName>)>,
    asks: Vec<(Ask, ChildName)>,
    status: Option<StatusChange>,
    release_for: Option<ChildName>,
    handover: bool,
    restart_planned: bool,
    /// Awake timers to set, by key.
    timers: Vec<(String, u64)>,
    /// A lost child whose hand-over time came.
    lost_handover: Option<ChildName>,
    /// The reason of a failed start this entry reports.
    failed_start: Option<String>,
    /// The start whose session reported: its result is written `ok`.
    settles_start: Option<EffectKey>,
}

/// A step computed outside the transaction. Its fields are private, so nothing but
/// [`prepare`] makes one and nothing changes it before [`commit`].
#[derive(Debug, Clone)]
pub struct Prepared {
    handler: String,
    claim: u64,
    abort: Option<String>,
    step: u64,
    output_state: Option<Value>,
    digests: Vec<String>,
    entry_seq: u64,
    input: StepInput,
    mission: MissionId,
    effects: Vec<(EffectKey, Proposed)>,
    revision: u64,
    builtin: Builtin,
    entry_count: u64,
}

impl Prepared {
    #[must_use]
    pub fn mission(&self) -> &MissionId {
        &self.mission
    }

    #[must_use]
    pub fn step(&self) -> u64 {
        self.step
    }

    /// Every effect's key, kernel ones first.
    #[must_use]
    pub fn keys(&self) -> Vec<EffectKey> {
        self.effects.iter().map(|(k, _)| *k).collect()
    }

    /// Each effect's argument digest, for the re-run check.
    #[must_use]
    pub fn digests(&self) -> &[String] {
        &self.digests
    }

    #[must_use]
    pub fn input(&self) -> &StepInput {
        &self.input
    }
}

/// What a commit did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    Step(u64),
    /// The step could not be computed; its entry stays pending (or is dropped at the
    /// third attempt) and nothing else changed.
    Aborted(String),
    /// The mission changed since `prepare`; nothing was written. Prepare it again.
    Stale,
}

/// Builds the input and computes the step without writing anything. `now` is the
/// time the caller read; restart windows are judged on its awake clock.
#[must_use]
pub fn prepare(
    tables: &Tables,
    mission: &MissionId,
    handlers: &dyn Handlers,
    now: Now,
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
    let builtin = builtins(tables, record, &entry, now, config);
    // An ended mission's re-open runs no handlers: it only re-opens.
    let output = if record.status == Status::Ended {
        HandlerOutput::default()
    } else {
        handlers.handle(&input)
    };
    let mut effects: Vec<Proposed> = builtin.effects.iter().map(|(p, _)| p.clone()).collect();
    effects.extend(output.effects.iter().map(|(h, r)| Proposed {
        request: r.clone(),
        origin: h.origin(),
    }));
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
            p.request
                .intent
                .as_ref()
                .is_ok_and(|i| i.command().class() != Class::Local)
        })
        .count();
    let abort = if keyed.len() > MAX_EFFECTS || outside > MAX_OUTSIDE {
        Some("step_limit".to_owned())
    } else if !config.on(Rule::ReferenceFailsOneEffect)
        && keyed.iter().any(|(_, p)| p.request.intent.is_err())
    {
        Some("reference".to_owned())
    } else {
        None
    };
    let digests = keyed
        .iter()
        .map(|(_, p)| match &p.request.intent {
            Ok(i) => i.digest(),
            Err(u) => format!("unresolved:{}:{}", u.command.name(), u.path),
        })
        .collect();
    Some(Prepared {
        mission: mission.clone(),
        entry_seq: entry.seq,
        entry_count: entry.count,
        revision: record.revision,
        claim: record.claim,
        step,
        input,
        output_state: output.state,
        handler: output.handler,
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

/// Whether the restart window has closed (or never opened) at `now`.
fn window_closed(row: &ChildRow, now: Now, config: &Config) -> bool {
    match row.window_start {
        None => true,
        Some(start) => {
            let passed = now.awake.saturating_sub(start);
            config.on(Rule::RestartWindow)
                && if config.on(Rule::WindowClosesAtEdge) {
                    passed >= row.window_secs
                } else {
                    passed > row.window_secs
                }
        }
    }
}

/// Whether supervision may restart this child now: a transient session child of an
/// active kept mission, within its window's limit, whose start is not unknown.
fn may_restart(
    tables: &Tables,
    row: &ChildRow,
    record: &crate::tables::MissionRecord,
    ignore_limit: bool,
    now: Now,
    config: &Config,
) -> bool {
    let start_unknown = row.start_fx.is_some_and(|key| {
        tables
            .effects
            .get(&(row.mission.clone(), key))
            .is_some_and(|fx| fx.state == EffectState::Unknown)
    });
    let restarts = if window_closed(row, now, config) {
        0
    } else {
        row.restarts
    };
    row.kind == ChildKind::Session
        && row.restart == Restart::Transient
        && (record.kept || !config.on(Rule::NoRestartUnlessKept))
        && (ignore_limit || restarts < row.max_restarts || !config.on(Rule::RestartLimit))
        && (!start_unknown || !config.on(Rule::NoRestartOnUnknown))
        && (record.status == Status::Active
            || (record.status == Status::Ending && !config.on(Rule::NoStartWhileEnding)))
}

fn restart(b: &mut Builtin, tables: &Tables, before: ChildRow, now: Now, config: &Config) {
    let mut row = before.clone();
    if window_closed(&row, now, config) {
        row.window_start = Some(now.awake);
        row.restarts = 1;
    } else {
        row.restarts = row.restarts.saturating_add(1);
    }
    row.generation = tables.next_generation(&row.mission, &row.name, config);
    row.status = ChildStatus::Starting;
    row.exit_reason = None;
    let intent = Intent::SessionStart {
        child: ChildSpec {
            name: row.name.clone(),
            restart: row.restart,
            max_restarts: row.max_restarts,
            window_secs: row.window_secs,
            harness: row.harness.clone(),
            cwd: row.cwd.clone(),
            template: row.template.clone(),
        },
        prompt: row.prompt.clone(),
        continues: Some(row.child.clone()),
        generation: row.generation,
    };
    b.effects
        .push((Proposed::kernel(intent), Some(row.name.clone())));
    b.rows.push(RowChange { before, after: row });
    b.restart_planned = true;
}

fn changed(b: &mut Builtin, before: ChildRow, after: ChildRow) {
    if before != after {
        b.rows.push(RowChange { before, after });
    }
}

fn supervision_about(mission: &MissionId, name: &ChildName) -> String {
    format!("{}#child={}", mission.address(), name.fragment())
}

#[allow(clippy::too_many_lines)]
fn builtins(
    tables: &Tables,
    record: &crate::tables::MissionRecord,
    entry: &Entry,
    now: Now,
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
            let Some(before) = row_of(name) else {
                return b;
            };
            let mut row = before.clone();
            if let ChildChange::Started { generation } | ChildChange::Exited { generation } = change
                && *generation == row.generation
                && config.on(Rule::ReportSettlesStart)
            {
                b.settles_start = row.start_fx.filter(|k| {
                    tables
                        .effects
                        .get(&(mission.clone(), *k))
                        .is_some_and(|fx| fx.state == EffectState::Started)
                });
            }
            match change {
                ChildChange::Started { generation } if *generation == row.generation => {
                    if let Some(child) = entry
                        .body
                        .get("child")
                        .and_then(Value::as_str)
                        .and_then(|c| ChildRef::parse(c).ok())
                    {
                        row.child = child;
                    }
                    if row.status == ChildStatus::Starting || row.status == ChildStatus::Lost {
                        row.status = ChildStatus::Running;
                    }
                    changed(&mut b, before, row);
                }
                ChildChange::Paused { generation, .. } if *generation == row.generation => {
                    if row.status == ChildStatus::Running {
                        row.status = ChildStatus::Paused;
                        changed(&mut b, before, row);
                    }
                }
                ChildChange::Resumed { generation, .. } if *generation == row.generation => {
                    if matches!(row.status, ChildStatus::Paused | ChildStatus::Lost) {
                        row.status = ChildStatus::Running;
                        changed(&mut b, before, row);
                    }
                }
                ChildChange::Lost { generation }
                    if *generation == row.generation && row.status.live() =>
                {
                    lost(&mut b, tables, record, before, entry, now, config);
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
                        && may_restart(tables, &row, record, false, now, config)
                    {
                        restart(&mut b, tables, before, now, config);
                    } else {
                        if reason == Outcome::Failed
                            && row.restart == Restart::Transient
                            && record.status == Status::Active
                            && record.kept
                            && row.kind == ChildKind::Session
                        {
                            b.asks.push((
                                Ask::supervision(
                                    supervision_about(mission, &row.name),
                                    &[
                                        ("restart_once", false),
                                        ("leave_stopped", true),
                                        ("pause_mission", true),
                                    ],
                                    "leave_stopped",
                                    now.calendar,
                                ),
                                row.name.clone(),
                            ));
                        }
                        row.status = ChildStatus::Exited;
                        row.exit_reason = Some(reason);
                        changed(&mut b, before, row);
                    }
                }
                _ => {}
            }
        }
        Occurrence::Timer { key, .. }
            if key == TIMER_STOP_NOW && record.status == Status::Ending =>
        {
            for row in tables.live_children(mission) {
                if row.kind == ChildKind::Session {
                    b.effects.push((
                        Proposed::kernel(Intent::SessionStop {
                            session: row.child.clone(),
                            mode: StopMode::Now,
                        }),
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
        Occurrence::Timer { key, .. } if key.starts_with(TIMER_LOST) => {
            let lost_one = key
                .strip_prefix(TIMER_LOST)
                .and_then(|rest| rest.rsplit_once("/g"))
                .and_then(|(name, g)| Some((ChildName::parse(name).ok()?, g.parse::<u32>().ok()?)));
            if let Some((name, generation)) = lost_one
                && let Some(row) = row_of(&name)
                && row.status == ChildStatus::Lost
                && row.generation == generation
            {
                b.lost_handover = Some(name);
            }
        }
        Occurrence::Decision {
            id,
            event: DecisionEvent::Answered,
        } => {
            let Some(d) = tables.decisions.get(id) else {
                return b;
            };
            let choice = d.answer.as_ref().map(|a| a.choice.as_str());
            if d.kind == DecisionKind::Supervision && choice == Some("pause_mission") {
                b.status = Some(StatusChange::Pause(PauseReason::Supervision));
            }
            if let (Some(name), Some("restart_once")) = (child_name_of(entry), choice)
                && let Some(row) = row_of(&name)
                && row.status == ChildStatus::Exited
                && may_restart(tables, &row, record, true, now, config)
            {
                restart(&mut b, tables, row, now, config);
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
            if let Some(before) = started_by.cloned() {
                let mut row = before.clone();
                row.status = ChildStatus::Exited;
                row.exit_reason = Some(Outcome::Failed);
                b.release_for = Some(row.name.clone());
                b.failed_start = Some(
                    entry
                        .body
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("failed")
                        .to_owned(),
                );
                changed(&mut b, before, row);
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
                // The command carries its issuer's authority, never more.
                b.effects.push((
                    Proposed {
                        request: Request::new(intent),
                        origin: entry.issuer.origin(),
                    },
                    None,
                ));
            }
        }
        _ => {}
    }
    b
}

/// A lost child is never restarted before its process is observed gone. In an
/// active mission the kernel stops it and waits [`LOST_HANDOVER_SECS`] of awake time
/// for that observation, then hands it to root.
fn lost(
    b: &mut Builtin,
    tables: &Tables,
    record: &crate::tables::MissionRecord,
    before: ChildRow,
    entry: &Entry,
    now: Now,
    config: &Config,
) {
    let gone = entry.body.get("gone").and_then(Value::as_bool) == Some(true);
    let may = may_restart(tables, &before, record, false, now, config);
    if may && (gone || !config.on(Rule::LostNeedsObservation)) {
        restart(b, tables, before, now, config);
        return;
    }
    let mut row = before.clone();
    if gone || !config.on(Rule::LostStaysLost) {
        row.status = ChildStatus::Exited;
        row.exit_reason = Some(Outcome::Failed);
        b.release_for = Some(row.name.clone());
        changed(b, before, row);
        return;
    }
    row.status = ChildStatus::Lost;
    if record.status == Status::Active && row.kind == ChildKind::Session {
        b.effects.push((
            Proposed::kernel(Intent::SessionStop {
                session: row.child.clone(),
                mode: StopMode::Now,
            }),
            None,
        ));
        let from = if config.on(Rule::LostTimerFromAwake) {
            now.awake
        } else {
            now.calendar
        };
        b.timers.push((
            format!("{TIMER_LOST}{}/g{}", row.name, row.generation),
            from.saturating_add(LOST_HANDOVER_SECS),
        ));
    }
    changed(b, before, row);
}

/// Commits a prepared step: the one write transaction of a step.
#[allow(clippy::too_many_lines)]
pub fn commit(
    tables: &mut Tables,
    prepared: Prepared,
    sink: &mut dyn LocalSink,
    now: Now,
    config: &Config,
) -> Committed {
    let mission = prepared.mission.clone();
    let Some(record) = tables.missions.get(&mission) else {
        return Committed::Stale;
    };
    let conditional = config.on(Rule::ConditionalCommit);
    // A move may have carried the entry to another mission since the step began.
    let entry_unchanged = tables.mailbox.get(&prepared.entry_seq).is_some_and(|e| {
        e.state == EntryState::Pending
            && (e.mission == mission || !conditional)
            && (e.count == prepared.entry_count || !config.on(Rule::EntryCountChecked))
    });
    let revision_moved = config.on(Rule::RevisionChecked) && record.revision != prepared.revision;
    if !entry_unchanged || (conditional && revision_moved) {
        return Committed::Stale;
    }
    // Each built-in row is written only over the row it was computed from.
    let rows_unchanged = prepared.builtin.rows.iter().all(|c| {
        tables
            .children
            .get(&(c.before.mission.clone(), c.before.name.clone()))
            == Some(&c.before)
    });
    if conditional && !rows_unchanged {
        return Committed::Stale;
    }
    // A key already written is a different step under the same number: refuse.
    if prepared
        .effects
        .iter()
        .any(|(k, _)| tables.effects.contains_key(&(mission.clone(), *k)))
    {
        return Committed::Stale;
    }
    if let Some(reason) = prepared.abort {
        return abort(tables, &mission, prepared.entry_seq, &reason, now);
    }
    let was_ended = record.status == Status::Ended;
    let definition = record.definition_hash.clone();
    let revision_before = record.revision;
    let kept = record.kept;
    let builtin = prepared.builtin;

    // Stage 1: the built-ins' changes to children and status.
    for change in &builtin.rows {
        tables.put_child(change.after.clone());
    }
    // The session's own report is its start's result.
    if let Some(key) = builtin.settles_start
        && let Some(fx) = tables.effects.get_mut(&(mission.clone(), key))
        && fx.state == EffectState::Started
    {
        fx.state = EffectState::Ok;
        fx.result = Some(serde_json::json!({ "reported": true }));
    }
    match &builtin.status {
        Some(StatusChange::Pause(reason)) => {
            if let Some(r) = tables.missions.get_mut(&mission) {
                r.status = Status::Paused;
                r.pause_reason = Some(*reason);
            }
            to_person(tables, &mission);
        }
        Some(StatusChange::Resume) => {
            if let Some(r) = tables.missions.get_mut(&mission) {
                r.status = Status::Active;
                r.pause_reason = None;
            }
        }
        Some(StatusChange::Reopen) => {
            if let Some(r) = tables.missions.get_mut(&mission) {
                r.status = Status::Active;
                r.outcome = None;
                r.outcome_reason = None;
                r.pause_reason = None;
                r.ending_since = None;
                r.ending_outcome = None;
            }
        }
        Some(StatusChange::BeginEnd(_)) | None => {}
    }
    let mut extra = Vec::new();
    if let Some(StatusChange::BeginEnd(outcome)) = &builtin.status {
        extra = begin_end(config, tables, &mission, *outcome, now, prepared.step);
    }
    for (ask, name) in &builtin.asks {
        let request = format!("{}@{}:{}", ask.about, prepared.claim, prepared.step);
        let mut d = Decision::open(
            &request,
            0,
            MissionId::root(),
            mission.clone(),
            Asker::Kernel,
            ask.clone(),
            &crate::grants::GrantSet::default(),
            false,
        );
        d.about = supervision_about(&mission, name);
        tables.decisions.insert(d.id.clone(), d);
    }
    for (key, due) in &builtin.timers {
        tables.timers.insert(
            (mission.clone(), key.clone()),
            Timer {
                due: *due,
                clock: Clock::Awake,
            },
        );
    }

    // The ephemeral built-in: no live child, no restart, no open supervision.
    let left = prepared.input.entry.kind == "child.left";
    let ends_ephemeral = config.on(Rule::EphemeralEnds)
        && ephemeral_done(tables, &mission, builtin.restart_planned, left);

    // Effects, kernel ones first.
    let mut keys = Vec::new();
    let restart_names: Vec<Option<ChildName>> =
        builtin.effects.iter().map(|(_, n)| n.clone()).collect();
    let mut ctx = Ctx {
        mission: &mission,
        now,
        finish: None,
        sink,
        config,
    };
    let mut refused_start: Option<String> = None;
    for (i, (key, proposed)) in prepared.effects.into_iter().enumerate() {
        keys.push(key);
        let restarted = restart_names.get(i).cloned().flatten();
        let row = plan_one(tables, &mut ctx, key, proposed, ends_ephemeral, restarted);
        if row.command.start_bearing() && row.state == EffectState::Failed {
            refused_start = row.reason.as_ref().map(reason_word);
        }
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
                now,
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

    // A Decision the handlers were asked and did not answer passes to the person.
    if let Occurrence::Decision {
        id,
        event: DecisionEvent::Asked,
    } = &occurrence_of(tables, prepared.entry_seq)
        && config.on(Rule::StagesPass)
        && let Some(d) = tables.decisions.get_mut(id)
    {
        pass_to(d, Stage::Person);
    }

    // State from the handlers.
    if let Some(Value::Object(state)) = prepared.output_state
        && let Some(r) = tables.missions.get_mut(&mission)
    {
        r.state = state;
    }

    // A lost child not observed gone in time goes to root.
    if let Some(name) = &builtin.lost_handover
        && let Some(row) = tables
            .children
            .get(&(mission.clone(), name.clone()))
            .cloned()
    {
        hand_to_root(
            tables,
            &mission,
            vec![row],
            now,
            prepared.claim,
            prepared.step,
        );
    }

    // The end: an ephemeral mission with nothing left, an ephemeral mission whose
    // first start never ran, or an ending mission with nothing live and no child
    // entry waiting, or at the hand-over.
    let ends_ephemeral = ends_ephemeral
        || (config.on(Rule::EphemeralEnds) && ephemeral_done(tables, &mission, false, left));
    // An exit releases the entries held for its child: the end waits for them too.
    let ends_ephemeral = ends_ephemeral
        && !(config.on(Rule::EndWaitsForChildEntries)
            && child_entries_waiting(tables, &mission, prepared.entry_seq));
    let status_now = tables.missions.get(&mission).map(|r| r.status);
    let never_ran = !kept
        && status_now == Some(Status::Active)
        && !was_ended
        && config.on(Rule::EphemeralEnds)
        && every_start_failed(tables, &mission);
    if never_ran && let Some(reason) = refused_start.or(builtin.failed_start.clone()) {
        end(tables, &mission, Outcome::Failed, config);
        if let Some(r) = tables.missions.get_mut(&mission) {
            r.outcome_reason = Some(reason);
        }
    } else if ends_ephemeral {
        let last = builtin
            .rows
            .iter()
            .filter_map(|c| c.after.exit_reason)
            .next_back()
            .unwrap_or(Outcome::Finished);
        end(tables, &mission, last, config);
    } else if status_now == Some(Status::Ending) {
        let waiting = config.on(Rule::EndWaitsForChildEntries)
            && child_entries_waiting(tables, &mission, prepared.entry_seq);
        if tables.live_children(&mission).next().is_none() && !waiting {
            let outcome = ending_outcome(tables, &mission);
            end(tables, &mission, outcome, config);
        } else if builtin.handover {
            if config.on(Rule::HandToRootAtTimeout) {
                let live: Vec<ChildRow> = tables.live_children(&mission).cloned().collect();
                hand_to_root(tables, &mission, live, now, prepared.claim, prepared.step);
                // What still waits is about children that already exited: the end
                // closes it as done, reason ended, instead of dropping it.
                close_exited_childrens_entries(tables, &mission, prepared.entry_seq, prepared.step);
            }
            let outcome = ending_outcome(tables, &mission);
            end(tables, &mission, outcome, config);
        }
    }

    // The entry, held entries it releases, the record, and the step row.
    if let Some(e) = tables.mailbox.get_mut(&prepared.entry_seq) {
        e.state = EntryState::Done;
        e.step = Some(prepared.step);
    }
    if let Some(name) = builtin.release_for {
        release_held(tables, &mission, &name);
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
            handler: prepared.handler,
            outcome: StepOutcome::Committed,
            reason: None,
            effects: keys,
        },
    );
    Committed::Step(prepared.step)
}

fn occurrence_of(tables: &Tables, seq: u64) -> Occurrence {
    tables
        .mailbox
        .get(&seq)
        .map_or(Occurrence::Started, |e| e.occurrence.clone())
}

fn reason_word(reason: &Reason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|v| match v {
            Value::String(s) => Some(s),
            Value::Object(m) => m.keys().next().cloned(),
            _ => None,
        })
        .unwrap_or_else(|| "failed".to_owned())
}

fn ending_outcome(tables: &Tables, mission: &MissionId) -> Outcome {
    tables
        .missions
        .get(mission)
        .and_then(|r| r.ending_outcome)
        .unwrap_or(Outcome::Stopped)
}

/// Whether an entry about one of `mission`'s children waits, besides `except`.
fn child_entries_waiting(tables: &Tables, mission: &MissionId, except: u64) -> bool {
    tables.mailbox.values().any(|e| {
        &e.mission == mission
            && e.seq != except
            && e.source == Source::Child
            && matches!(e.state, EntryState::Pending | EntryState::Held)
    })
}

/// Closes the entries still waiting about `mission`'s children (all of them exited,
/// once the live ones are handed to root) as done by this step, reason ended.
fn close_exited_childrens_entries(
    tables: &mut Tables,
    mission: &MissionId,
    except: u64,
    step: u64,
) {
    for e in tables.mailbox.values_mut() {
        if &e.mission == mission
            && e.seq != except
            && e.source == Source::Child
            && matches!(e.state, EntryState::Pending | EntryState::Held)
        {
            e.state = EntryState::Done;
            e.step = Some(step);
            e.reason = Some("ended".to_owned());
        }
    }
}

/// Whether every child row `mission` ever had (none counts) came from a start that
/// failed: then no child of it ever ran.
fn every_start_failed(tables: &Tables, mission: &MissionId) -> bool {
    tables
        .children
        .values()
        .filter(|r| &r.mission == mission)
        .all(|r| {
            r.status == ChildStatus::Exited
                && r.start_fx.is_some_and(|k| {
                    tables
                        .effects
                        .get(&(mission.clone(), k))
                        .is_some_and(|fx| fx.state == EffectState::Failed)
                })
        })
        && !tables.generations.iter().any(|((m, n), _)| {
            m == mission && !tables.children.contains_key(&(m.clone(), n.clone()))
        })
}

fn release_held(tables: &mut Tables, mission: &MissionId, name: &ChildName) {
    let held: Vec<u64> = tables
        .mailbox
        .values()
        .filter(|e| {
            &e.mission == mission && e.state == EntryState::Held && e.held_by.as_ref() == Some(name)
        })
        .map(|e| e.seq)
        .collect();
    let ended = tables
        .missions
        .get(mission)
        .is_some_and(|r| r.status == Status::Ended);
    for seq in held {
        let ready = tables.next_seq;
        tables.next_seq = tables.next_seq.saturating_add(1);
        if let Some(e) = tables.mailbox.get_mut(&seq) {
            e.state = if ended {
                EntryState::Dropped
            } else {
                EntryState::Pending
            };
            e.ready = ready;
            e.reason = Some("released".to_owned());
        }
    }
}

/// A mission that cannot run its handlers (paused) holds no Decision from the
/// person: its open Decisions at a handler stage pass to the person.
fn to_person(tables: &mut Tables, mission: &MissionId) {
    for d in tables.decisions.values_mut() {
        if &d.mission == mission && d.state == DecisionState::Open {
            pass_to(d, Stage::Person);
        }
    }
}

fn abort(tables: &mut Tables, mission: &MissionId, seq: u64, reason: &str, now: Now) -> Committed {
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
        let about = format!("{}#entry={seq}", mission.address());
        let d = Decision::open(
            &about,
            0,
            MissionId::root(),
            mission.clone(),
            Asker::Kernel,
            Ask::supervision(
                about.clone(),
                &[("retry", false), ("skip_entry", true), ("end", false)],
                "skip_entry",
                now.calendar,
            ),
            &crate::grants::GrantSet::default(),
            false,
        );
        tables.decisions.insert(d.id.clone(), d);
    }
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
    now: Now,
    /// A `mission.finish` carried out in this step.
    finish: Option<Outcome>,
    sink: &'a mut dyn LocalSink,
    config: &'a Config,
}

/// Whether `origin` may carry out `intent` in `mission`: the kernel's own effects
/// (stops, timers) need no grant except a start; the person's and root's rules' are
/// checked against root's grants (the person's); everything else against what the
/// mission holds. Every field of the grant is compared.
fn permitted(
    tables: &Tables,
    mission: &MissionId,
    origin: &Origin,
    intent: &Intent,
    at: u64,
) -> bool {
    let command = intent.command();
    if command.own_mission_always()
        || (*origin == Origin::Kernel && command != Command::SessionStart)
    {
        return true;
    }
    let holder = match origin {
        Origin::Person | Origin::RootRule(_) => MissionId::root(),
        _ => mission.clone(),
    };
    let Some(held) = tables.missions.get(&holder).map(|r| &r.held) else {
        return false;
    };
    let (harness, path) = intent.harness_and_path();
    held.permits(&Act {
        command: command.name(),
        target: &intent.target(),
        harness,
        path,
        at,
    })
}

/// Plans one effect: refuses it as a `failed` row, writes it `planned`, or, for a
/// local effect, carries it out and writes `ok` or `failed`.
#[allow(clippy::too_many_lines)]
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
    let intent = match &proposed.request.intent {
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
    let once = proposed.request.once.clone();
    if !config.on(Rule::OnceClaimedOnStart)
        && let Some(once) = &once
        && !tables.once.contains_key(&(mission.clone(), once.clone()))
    {
        tables.once.insert((mission.clone(), once.clone()), key);
    }
    let name_live = |name: &ChildName| {
        tables
            .children
            .get(&(mission.clone(), name.clone()))
            .is_some_and(|r| r.status.live())
    };
    let mut refusal = None;
    if let Err(reason) = crate::vocabulary::admit_effect(&proposed.origin, command, config) {
        refusal = Some(reason);
    } else if !permitted(tables, mission, &proposed.origin, &intent, ctx.now.calendar) {
        refusal = Some(Reason::Grant);
    } else if command.start_bearing() && ends_ephemeral && proposed.origin != Origin::Kernel {
        refusal = Some(Reason::EphemeralDone);
    } else if command.start_bearing() && status != Status::Active {
        let ending_ok = status == Status::Ending && !config.on(Rule::NoStartWhileEnding);
        if !ending_ok {
            refusal = Some(if status == Status::Paused {
                Reason::Paused
            } else {
                Reason::Ending
            });
        }
    } else if match &intent {
        Intent::SessionStart { child, .. } => restarted.is_none() && name_live(&child.name),
        Intent::MissionStart { name, .. } => name_live(name),
        _ => false,
    } {
        refusal = Some(Reason::NameTaken);
    }
    if refusal.is_none()
        && command.class() != Class::Local
        && tables.unknown_blocks(mission, &intent, config)
    {
        refusal = Some(Reason::UnknownPending);
    }
    let claimed_by = once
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
            && let Some(child) = tables
                .children
                .get(&(mission.clone(), name.clone()))
                .cloned()
        {
            // A refused restart leaves the child exited.
            tables.put_child(ChildRow {
                status: ChildStatus::Exited,
                exit_reason: Some(Outcome::Failed),
                ..child
            });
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
        let mut minted = None;
        if let Intent::SessionStart { child, prompt, .. } = &intent {
            let session = ChildRef::minted_session(mission, key);
            let existing = tables
                .children
                .get(&(mission.clone(), child.name.clone()))
                .cloned();
            let generation = if restarted.is_some() {
                existing.as_ref().map_or(1, |r| r.generation)
            } else {
                tables.next_generation(mission, &child.name, config)
            };
            let base = existing.unwrap_or(ChildRow {
                mission: mission.clone(),
                name: child.name.clone(),
                child: session.clone(),
                kind: ChildKind::Session,
                restart: child.restart,
                max_restarts: child.max_restarts.min(10),
                window_secs: child.window_secs,
                restarts: 0,
                window_start: None,
                generation,
                status: ChildStatus::Starting,
                exit_reason: None,
                start_fx: None,
                prompt: prompt.clone(),
                harness: child.harness.clone(),
                cwd: child.cwd.clone(),
                template: child.template.clone(),
            });
            tables.put_child(ChildRow {
                child: session.clone(),
                generation,
                status: ChildStatus::Starting,
                exit_reason: None,
                start_fx: Some(key),
                ..base
            });
            minted = Some(session);
        }
        if let Intent::SessionStop { session, .. } = &intent
            && let Some(c) = tables
                .children
                .values()
                .find(|r| &r.mission == mission && &r.child == session)
                .cloned()
            && matches!(
                c.status,
                ChildStatus::Running | ChildStatus::Paused | ChildStatus::Starting
            )
        {
            tables.put_child(ChildRow {
                status: ChildStatus::Stopping,
                ..c
            });
        }
        let mut r = row(
            mission,
            key,
            intent,
            &proposed,
            EffectState::Planned,
            None,
            config,
        );
        r.child = minted;
        return r;
    }
    let result = carry_out_local(tables, ctx, key, &intent, &proposed.origin);
    match result {
        Ok(value) => {
            if let Some(once) = &once {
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
        once: proposed.request.once.clone(),
        child: None,
        state,
        reason,
        result: None,
        resolved_by: None,
        notify: proposed.request.notify,
    }
}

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
            // A mission's own timers are calendar time.
            tables.timers.insert(
                (mission.clone(), k.clone()),
                Timer {
                    due: *due,
                    clock: Clock::Calendar,
                },
            );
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
                    ctx.now.calendar,
                    config,
                )
                .ok_or(Reason::Grant)?;
            let generation = tables.next_generation(mission, name, config);
            tables.put_child(ChildRow {
                mission: mission.clone(),
                name: name.clone(),
                child: ChildRef::of_mission(&id),
                kind: ChildKind::Mission,
                restart: Restart::Temporary,
                max_restarts: 0,
                window_secs: 0,
                restarts: 0,
                window_start: None,
                generation,
                status: ChildStatus::Running,
                exit_reason: None,
                start_fx: Some(key),
                prompt: crate::effects::PromptRef::FromMission,
                harness: None,
                cwd: None,
                template: None,
            });
            Ok(json!({ "mission": id.address() }))
        }
        Intent::DecisionAnswer { decision, choice } => {
            let stage = origin
                .stage()
                .ok_or_else(|| Reason::Named("no_stage".to_owned()))?;
            let d = tables.decisions.get_mut(decision).ok_or(Reason::Invalid)?;
            if stage != Stage::Person {
                if &d.mission != mission {
                    // Only the mission whose handlers answer it may answer from a step.
                    return Err(Reason::Named("stage".to_owned()));
                }
                if config.on(Rule::StagesPass) {
                    // Stages run in order within one step: a later stage answering
                    // means each earlier one passed.
                    pass_to(d, stage);
                }
            }
            crate::txs::answer_at(tables, decision, stage, choice, ctx.now, config)
                .map(|()| Value::Null)
                .map_err(|e| Reason::Named(format!("{e:?}").to_lowercase()))
        }
        other => ctx
            .sink
            .carry_out(mission, key, other)
            .map_err(Reason::Named),
    }
}

/// A child mission's id, derived from the address of the effect that starts it (its
/// parent, the claim, the step, and the index), so a re-run of the step names the
/// same mission and two hosts under different claims name different ones.
#[must_use]
pub fn child_mission_id(parent: &MissionId, key: EffectKey) -> MissionId {
    let id = format!("m_{}", crate::ids::digits26(&key.address(parent)));
    MissionId::parse(&id).unwrap_or_else(|_| MissionId::root())
}

/// Begins the end: status `ending`, its planned starts failed, `mission.ending` to
/// every child mission, and the two end timers on awake time. Returns a `turn_end`
/// stop for every live session child, including one whose start is in flight (the
/// executor holds that stop until the session's record exists), which the step plans
/// as kernel effects.
fn begin_end(
    config: &Config,
    tables: &mut Tables,
    mission: &MissionId,
    outcome: Outcome,
    now: Now,
    step: u64,
) -> Vec<Proposed> {
    let Some(r) = tables.missions.get_mut(mission) else {
        return Vec::new();
    };
    r.status = Status::Ending;
    r.pause_reason = None;
    r.ending_since = Some(now.awake);
    r.ending_outcome = Some(outcome);
    for (key, secs) in [
        (TIMER_STOP_NOW, END_STOP_NOW_SECS),
        (TIMER_HANDOVER, END_HANDOVER_SECS),
    ] {
        tables.timers.insert(
            (mission.clone(), key.to_owned()),
            Timer {
                due: now.awake.saturating_add(secs),
                clock: Clock::Awake,
            },
        );
    }
    fail_planned_starts(tables, mission, config);
    to_person(tables, mission);
    let live: Vec<ChildRow> = tables.live_children(mission).cloned().collect();
    let mut stops = Vec::new();
    for row in live {
        match row.kind {
            ChildKind::Session => {
                stops.push(Proposed::kernel(Intent::SessionStop {
                    session: row.child.clone(),
                    mode: StopMode::TurnEnd,
                }));
            }
            ChildKind::Mission => {
                if let Some(id) = row.child.mission() {
                    tables.accept(
                        Arrival {
                            mission: id,
                            issuer: Issuer::kernel(),
                            occurrence: Occurrence::Control {
                                request: format!("end/{mission}/{step}"),
                                command: Control::Ending,
                            },
                            subject: mission.address(),
                            body: Value::Null,
                            at: now.calendar,
                            coalesce_state: false,
                            hold: None,
                        },
                        config,
                    );
                }
            }
        }
    }
    stops
}

/// The end fails the mission's planned starts: none of them may run once the mission
/// is ending, and their rows are left exited.
fn fail_planned_starts(tables: &mut Tables, mission: &MissionId, config: &Config) {
    if !config.on(Rule::EndFailsPlanned) {
        return;
    }
    {
        let planned: Vec<EffectKey> = tables
            .effects
            .values()
            .filter(|fx| {
                &fx.mission == mission
                    && fx.state == EffectState::Planned
                    && fx.command.start_bearing()
            })
            .map(|fx| fx.key)
            .collect();
        for key in planned {
            if let Some(fx) = tables.effects.get_mut(&(mission.clone(), key)) {
                fx.state = EffectState::Failed;
                fx.reason = Some(Reason::Ending);
            }
            if let Some(row) = tables
                .children
                .values()
                .find(|r| &r.mission == mission && r.start_fx == Some(key))
                .cloned()
            {
                tables.put_child(ChildRow {
                    status: ChildStatus::Exited,
                    exit_reason: Some(Outcome::Failed),
                    ..row
                });
            }
        }
    }
}

/// The mission becomes `ended`: its open Decisions are withdrawn, its waiting
/// entries dropped, and its timers removed, in the same transaction.
pub(crate) fn end(tables: &mut Tables, mission: &MissionId, outcome: Outcome, config: &Config) {
    fail_planned_starts(tables, mission, config);
    if let Some(r) = tables.missions.get_mut(mission) {
        r.status = Status::Ended;
        r.outcome = Some(outcome);
    }
    if config.on(Rule::WithdrawOnEnd) {
        for d in tables.decisions.values_mut() {
            if d.withdrawn_by_end_of(mission) {
                d.state = DecisionState::Withdrawn;
                d.reason = Some("ended".to_owned());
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

/// Hands `rows` to root in one transaction: each becomes root's, named by its
/// mission and name, with one `supervision` Decision each, which belongs to root, and
/// its waiting entries move to root with it.
fn hand_to_root(
    tables: &mut Tables,
    mission: &MissionId,
    rows: Vec<ChildRow>,
    now: Now,
    claim: u64,
    step: u64,
) {
    let root = MissionId::root();
    let next_seq = tables.log.len() as u64 + 1;
    for row in rows {
        tables
            .children
            .remove(&(row.mission.clone(), row.name.clone()));
        let name = ChildName::handed(mission, &row.name);
        tables.stays.push(crate::tables::Stay {
            child: row.child.clone(),
            mission: root.clone(),
            name: name.clone(),
            from_seq: next_seq,
        });
        let request = format!("{}#handed@{mission}:{claim}:{step}", row.child);
        let d = Decision::open(
            &request,
            0,
            root.clone(),
            root.clone(),
            Asker::Kernel,
            Ask::supervision(
                row.child.to_string(),
                &[("stop_now", false), ("leave_running", true)],
                "leave_running",
                now.calendar,
            ),
            &crate::grants::GrantSet::default(),
            false,
        );
        tables.decisions.insert(d.id.clone(), d);
        let waiting: Vec<u64> = tables
            .mailbox
            .values()
            .filter(|e| {
                &e.mission == mission
                    && matches!(e.state, EntryState::Pending | EntryState::Held)
                    && matches!(&e.occurrence, Occurrence::Child { name: n, .. } if *n == row.name)
            })
            .map(|e| e.seq)
            .collect();
        for seq in waiting {
            if let Some(e) = tables.mailbox.get_mut(&seq) {
                tables.keys.remove(&(mission.clone(), e.key.clone()));
                e.mission = root.clone();
                e.key = format!("handed/{mission}/{}", e.key);
                tables.keys.insert((root.clone(), e.key.clone()), seq);
            }
        }
        tables.put_child(ChildRow {
            mission: root.clone(),
            name,
            status: ChildStatus::Handed,
            ..row
        });
    }
    tables.touch(&root);
}
