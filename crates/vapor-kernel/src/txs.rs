//! The kernel's other transactions: routing the log into mailboxes, starting and
//! settling effects, answering Decisions, firing timers, wrapper reports, the
//! reconciliation of children at start-up, and moving a child between missions.
//! Each checks first and writes after, so a refused one changed nothing.

use serde_json::{Value, json};

use crate::decisions::{
    Answer, AnswerRefused, Ask, Asker, Decision, DecisionKind, DecisionState, Stage, check_answer,
};
use crate::effects::{Class, EffectState, Intent, Outcome, Reason, ResolvedBy, Settle};
use crate::grants::GrantSet;
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId};
use crate::mailbox::{
    Accepted, Arrival, ChildChange, DecisionEvent, EffectResult, Occurrence, RESERVED_FAMILIES,
};
use crate::tables::{ChildKind, ChildStatus, LogKind, Status, Stay, Tables};
use crate::{Config, Rule};

/// How many log events one router transaction routes at most.
pub const ROUTE_BATCH: usize = 16;

fn arrival(
    mission: &MissionId,
    occurrence: Occurrence,
    subject: String,
    body: Value,
    at: u64,
) -> Arrival {
    Arrival {
        mission: mission.clone(),
        occurrence,
        subject,
        body,
        at,
        coalesce_state: false,
        hold: None,
    }
}

/// One router transaction: up to [`ROUTE_BATCH`] events from the cursor, every entry
/// they route to, and the cursor, together. Returns how many events it passed.
pub fn route(tables: &mut Tables, config: &Config) -> usize {
    let start = usize::try_from(tables.cursor).unwrap_or(usize::MAX);
    let events: Vec<_> = tables
        .log
        .iter()
        .skip(start)
        .take(ROUTE_BATCH)
        .cloned()
        .collect();
    for event in &events {
        let mut deliveries: Vec<Arrival> = Vec::new();
        match &event.kind {
            LogKind::Moved { child, from, to } => {
                if config.on(Rule::LeftByRouter) {
                    deliveries.extend(move_entries(event.seq, child, from, to, event.at));
                }
            }
            LogKind::SessionStarted { generation }
            | LogKind::NeedsYou { generation, .. }
            | LogKind::SessionEnded { generation, .. } => {
                let stay = event
                    .session
                    .as_ref()
                    .and_then(|s| tables.stay_at(s, event.seq))
                    .filter(|s| !s.mission.is_root())
                    .cloned();
                if let Some(stay) = stay {
                    let generation = *generation;
                    let (change, body) = match &event.kind {
                        LogKind::SessionStarted { .. } => (
                            ChildChange::Started { generation },
                            json!({ "child": stay.child.to_string() }),
                        ),
                        LogKind::NeedsYou { on: true, .. } => (
                            ChildChange::Paused {
                                log_seq: event.seq,
                                generation,
                            },
                            json!({}),
                        ),
                        LogKind::NeedsYou { on: false, .. } => (
                            ChildChange::Resumed {
                                log_seq: event.seq,
                                generation,
                            },
                            json!({}),
                        ),
                        LogKind::SessionEnded { reason, .. } => (
                            ChildChange::Exited { generation },
                            json!({ "reason": outcome_word(*reason) }),
                        ),
                        _ => continue,
                    };
                    deliveries.push(arrival(
                        &stay.mission,
                        Occurrence::Child {
                            name: stay.name.clone(),
                            change,
                        },
                        stay.child.to_string(),
                        body,
                        event.at,
                    ));
                }
            }
            LogKind::Other(kind) => {
                if !RESERVED_FAMILIES.iter().any(|f| kind.starts_with(f)) {
                    for record in tables.missions.values() {
                        if record.id.is_root()
                            || !record.subscriptions.iter().any(|p| p.matches(kind))
                        {
                            continue;
                        }
                        let own = event.mission.as_ref() == Some(&record.id)
                            || event
                                .session
                                .as_ref()
                                .and_then(|s| tables.stay_at(s, event.seq))
                                .is_some_and(|s| s.mission == record.id)
                            || record
                                .held
                                .0
                                .iter()
                                .any(|g| g.events.iter().any(|p| p.matches(&event.subject)));
                        if own {
                            deliveries.push(arrival(
                                &record.id,
                                Occurrence::Log {
                                    seq: event.seq,
                                    kind: kind.clone(),
                                },
                                event.subject.clone(),
                                json!({ "type": kind }),
                                event.at,
                            ));
                        }
                    }
                }
            }
        }
        for d in deliveries {
            tables.accept(d, config);
        }
        tables.cursor = tables.cursor.saturating_add(1);
    }
    events.len()
}

fn move_entries(
    seq: u64,
    child: &ChildRef,
    from: &MissionId,
    to: &MissionId,
    at: u64,
) -> [Arrival; 2] {
    let body = json!({ "child": child.to_string() });
    [
        arrival(
            from,
            Occurrence::Moved { seq, joined: false },
            child.to_string(),
            body.clone(),
            at,
        ),
        arrival(
            to,
            Occurrence::Moved { seq, joined: true },
            child.to_string(),
            body,
            at,
        ),
    ]
}

pub(crate) fn outcome_word(o: Outcome) -> &'static str {
    match o {
        Outcome::Finished => "finished",
        Outcome::Stopped => "stopped",
        Outcome::Failed => "failed",
    }
}

/// Why a start, a settle, or a move changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NoRow,
    NotPlanned,
    /// A result is already written.
    Settled,
    /// The report's generation is below the row's: the wrapper is fenced and exits.
    Fenced,
    NoChild,
    Target,
}

/// The loop takes a `planned` outside row and writes it `started`, re-checking what
/// may have changed since the step: the subject is still this mission's child, the
/// mission is still active for a start, no row of the same command and subject is
/// `unknown`, and the `once` key is free (and then claimed). Otherwise the row is
/// `failed` and nothing outside is touched.
pub fn start(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    at: u64,
    config: &Config,
) -> Result<Option<Reason>, Refused> {
    let row = tables
        .effects
        .get(&(mission.clone(), key))
        .ok_or(Refused::NoRow)?;
    if row.state != EffectState::Planned || row.class == Class::Local {
        return Err(Refused::NotPlanned);
    }
    let intent = row.intent.clone();
    let once = row.once.clone();
    let command = row.command;
    let status = tables
        .missions
        .get(mission)
        .map_or(Status::Ended, |r| r.status);
    let mut refusal = None;
    if config.on(Rule::StartChecksParent)
        && let Some(child) = intent.target_child()
        && tables
            .parent_of(child)
            .is_none_or(|r| &r.mission != mission)
    {
        refusal = Some(Reason::Moved);
    }
    if refusal.is_none() && command.start_bearing() && status != Status::Active {
        let ending_ok = status == Status::Ending && !config.on(Rule::NoStartWhileEnding);
        if !ending_ok {
            refusal = Some(if status == Status::Paused {
                Reason::Paused
            } else {
                Reason::Ending
            });
        }
    }
    if refusal.is_none() && tables.unknown_blocks(mission, &intent, config) {
        refusal = Some(Reason::UnknownPending);
    }
    let mut first = None;
    if refusal.is_none()
        && let Some(once) = &once
        && let Some(claimed) = tables.once.get(&(mission.clone(), once.clone()))
        && *claimed != key
    {
        refusal = Some(Reason::Duplicate);
        first = Some(*claimed);
    }
    if let Some(reason) = refusal {
        if let Some(row) = tables.effects.get_mut(&(mission.clone(), key)) {
            row.state = EffectState::Failed;
            row.reason = Some(reason.clone());
            row.result = first.map(|f| json!({ "first": f.to_string() }));
        }
        result_entry(tables, mission, key, EffectResult::Failed, at, config);
        return Ok(Some(reason));
    }
    if let Some(once) = once {
        tables.once.entry((mission.clone(), once)).or_insert(key);
    }
    if let Some(row) = tables.effects.get_mut(&(mission.clone(), key)) {
        row.state = EffectState::Started;
    }
    Ok(None)
}

fn result_entry(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    result: EffectResult,
    at: u64,
    config: &Config,
) {
    let Some(row) = tables.effects.get(&(mission.clone(), key)) else {
        return;
    };
    let body = json!({
        "key": key.to_string(),
        "command": row.command.name(),
        "reason": row.reason.as_ref().map(|r| format!("{r:?}")),
        "result": row.result,
    });
    tables.accept(
        arrival(
            mission,
            Occurrence::Effect { key, result },
            key.address(mission),
            body,
            at,
        ),
        config,
    );
}

/// Writes an outside or model effect's result, with its entry, in one transaction:
/// from `started` (the executor's answer or the observation at start-up), or from
/// `unknown` by a later exact observation. A result once written never changes
/// otherwise. An `unknown` result opens the `uncertain_outcome` Decision.
pub fn settle(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    result: Settle,
    at: u64,
    config: &Config,
) -> Result<(), Refused> {
    let row = tables
        .effects
        .get(&(mission.clone(), key))
        .ok_or(Refused::NoRow)?;
    let from_unknown = row.state == EffectState::Unknown;
    match (row.state, &result) {
        (EffectState::Started, _) | (EffectState::Unknown, Settle::Ok(_) | Settle::Failed(_)) => {}
        _ => return Err(Refused::Settled),
    }
    let command = row.command;
    let class = row.class;
    let notify = row.notify;
    let (state, reason, value, entry) = match result {
        Settle::Ok(v) => (
            EffectState::Ok,
            None,
            Some(v),
            if class == Class::Model {
                Some(EffectResult::ManagerAnswered)
            } else {
                notify.then_some(EffectResult::Ok)
            },
        ),
        Settle::Failed(r) => (
            EffectState::Failed,
            Some(r),
            None,
            Some(EffectResult::Failed),
        ),
        Settle::Unknown(r) => (
            EffectState::Unknown,
            Some(r),
            None,
            Some(EffectResult::Unknown),
        ),
    };
    if let Some(row) = tables.effects.get_mut(&(mission.clone(), key)) {
        row.state = state;
        row.reason = reason;
        if value.is_some() {
            row.result.clone_from(&value);
        }
        if from_unknown {
            row.resolved_by = Some(ResolvedBy::Observe);
        }
    }
    if from_unknown {
        let about = key.address(mission);
        for d in tables.decisions.values_mut() {
            if d.about == about && d.state == DecisionState::Open {
                d.state = DecisionState::Withdrawn;
            }
        }
    }
    if state == EffectState::Ok
        && command == crate::effects::Command::SessionStart
        && let Some(session) = value
            .as_ref()
            .and_then(|v| v.get("session"))
            .and_then(Value::as_str)
            .and_then(|s| ChildRef::parse(s).ok())
    {
        dispatched(tables, mission, key, &session, 0, config);
    }
    if let Some(entry) = entry {
        result_entry(tables, mission, key, entry, at, config);
    }
    if state == EffectState::Unknown {
        let about = key.address(mission);
        let ask = Ask::uncertain_outcome(about.clone(), command.repeat_safe(), at, config);
        let id = DecisionId::from_request(&about);
        let grants = tables
            .missions
            .get(mission)
            .map(|r| r.held.clone())
            .unwrap_or_default();
        let d = Decision::open(
            id.clone(),
            mission.clone(),
            mission.clone(),
            Asker::Kernel,
            ask,
            &grants,
        );
        let asked = d.stage != Stage::Person;
        tables.decisions.entry(id.clone()).or_insert(d);
        if asked {
            tables.accept(
                arrival(
                    mission,
                    Occurrence::Decision {
                        id,
                        event: DecisionEvent::Asked,
                    },
                    about,
                    Value::Null,
                    at,
                ),
                config,
            );
        }
    }
    Ok(())
}

/// The executor wrote a keyed session record for a start: the child row now names it,
/// the router routes its events to this mission from here on, and a kept mission
/// reserves fuel for it.
pub fn dispatched(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    session: &ChildRef,
    reserve: u64,
    config: &Config,
) {
    let name = tables
        .children
        .values()
        .find(|r| &r.mission == mission && r.start_fx == Some(key))
        .map(|r| r.name.clone());
    let Some(name) = name else {
        return;
    };
    if tables
        .stays
        .iter()
        .any(|s| &s.child == session && &s.mission == mission)
    {
        return;
    }
    if let Some(row) = tables.children.get_mut(&(mission.clone(), name.clone())) {
        if row.child.as_ref().is_some_and(|old| old != session) && !config.on(Rule::LogicalChild) {
            // A row keyed by the session record: a continuation is a new row, and its
            // restarts start again from zero.
            row.restarts = 0;
        }
        row.child = Some(session.clone());
    }
    tables.stays.push(Stay {
        child: session.clone(),
        mission: mission.clone(),
        name,
        from_seq: tables.log.len() as u64 + 1,
    });
    let kept = tables.missions.get(mission).is_some_and(|r| r.kept);
    if kept && reserve > 0 {
        tables
            .reservations
            .insert((mission.clone(), session.clone()), reserve);
    }
}

/// What a wrapper reports about its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Started,
    NeedsYou(bool),
    Ended(Outcome),
}

/// A wrapper's report becomes a logged event, unless its generation is below the
/// child row's: then it is refused, and the wrapper exits on the refusal.
pub fn report(
    tables: &mut Tables,
    session: &ChildRef,
    generation: u32,
    report: Report,
    at: u64,
    config: &Config,
) -> Result<u64, Refused> {
    let row = tables.parent_of(session).ok_or(Refused::NoChild)?;
    if config.on(Rule::ReportFence) && generation < row.generation {
        return Err(Refused::Fenced);
    }
    let mission = row.mission.clone();
    let kind = match report {
        Report::Started => LogKind::SessionStarted { generation },
        Report::NeedsYou(on) => LogKind::NeedsYou { on, generation },
        Report::Ended(reason) => LogKind::SessionEnded { generation, reason },
    };
    Ok(tables.append_log(kind, Some(session.clone()), Some(mission), at))
}

/// What start-up reconciliation found for a session child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    /// Its wrapper reported since the start: nothing to do.
    Fine,
    /// The session record ended while the daemon was down.
    Ended(Outcome),
    /// Marked lost; `gone` is an exact observation that its process is gone.
    Lost { gone: bool },
}

/// One reconciliation transaction for one child: a `child.exited` or `child.lost`
/// entry, keyed by generation so a second run delivers nothing new.
pub fn reconcile(
    tables: &mut Tables,
    mission: &MissionId,
    name: &ChildName,
    found: Reconciled,
    at: u64,
    config: &Config,
) {
    let Some(row) = tables.children.get(&(mission.clone(), name.clone())) else {
        return;
    };
    if row.kind != ChildKind::Session || !row.status.live() || row.child.is_none() {
        return;
    }
    let generation = row.generation;
    let subject = row
        .child
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let was_lost = row.status == ChildStatus::Lost;
    let (change, body) = match found {
        Reconciled::Fine => return,
        Reconciled::Ended(reason) => (
            ChildChange::Exited { generation },
            json!({ "reason": outcome_word(reason) }),
        ),
        Reconciled::Lost { gone: true } if was_lost => (
            ChildChange::Exited { generation },
            json!({ "reason": "failed", "was_lost": true }),
        ),
        Reconciled::Lost { gone } => (ChildChange::Lost { generation }, json!({ "gone": gone })),
    };
    tables.accept(
        arrival(
            mission,
            Occurrence::Child {
                name: name.clone(),
                change,
            },
            subject,
            body,
            at,
        ),
        config,
    );
}

/// Answers a Decision by the conditional write, and in the same transaction tells the
/// mission it concerns and carries out the consequence the kernel owns.
pub fn answer(
    tables: &mut Tables,
    id: &DecisionId,
    stage: Stage,
    choice: &str,
    answering: Option<&GrantSet>,
    at: u64,
    config: &Config,
) -> Result<(), AnswerRefused> {
    let d = tables.decisions.get(id).ok_or(AnswerRefused::NotOffered)?;
    let answer = check_answer(d, stage, choice, answering, config)?;
    write_answer(tables, id, answer, at, config);
    Ok(())
}

fn write_answer(tables: &mut Tables, id: &DecisionId, answer: Answer, at: u64, config: &Config) {
    let Some(d) = tables.decisions.get_mut(id) else {
        return;
    };
    d.state = DecisionState::Answered;
    d.answer = Some(answer.clone());
    let d = d.clone();
    let concerns = d.concerns.clone();
    let child_name = d
        .about
        .split_once("#child=")
        .and_then(|(_, n)| ChildName::parse(n).ok());
    match (d.kind, answer.choice.as_str()) {
        (DecisionKind::UncertainOutcome, choice) => {
            let key = d.about.split_once("#fx=").and_then(|(_, k)| parse_key(k));
            if let Some(key) = key
                && let Some(row) = tables.effects.get_mut(&(concerns.clone(), key))
                && row.state == EffectState::Unknown
            {
                match choice {
                    "it_happened" => row.state = EffectState::Ok,
                    "it_did_not" | "retry" => row.state = EffectState::Failed,
                    _ => {}
                }
                if choice != "leave_unknown" {
                    row.resolved_by = Some(ResolvedBy::Decision(id.clone()));
                }
                let did_not = matches!(choice, "it_did_not" | "retry");
                if choice == "retry" {
                    let mut intent = row.intent.clone();
                    if let Intent::SessionStart {
                        child, generation, ..
                    } = &mut intent
                    {
                        // A retry is a new start of the same child: the step gives it
                        // the next generation.
                        let _ = child;
                        *generation = 0;
                    }
                    tables.accept(
                        arrival(
                            &concerns,
                            Occurrence::Command {
                                request: format!("{id}/retry"),
                            },
                            concerns.address(),
                            json!({ "intent": intent }),
                            at,
                        ),
                        config,
                    );
                }
                if did_not
                    && let Some(child) = tables.children.values_mut().find(|r| {
                        r.mission == concerns
                            && r.start_fx == Some(key)
                            && r.status == ChildStatus::Starting
                    })
                {
                    // The person says the start did not happen: no process carries it.
                    child.status = ChildStatus::Exited;
                    child.exit_reason = Some(Outcome::Failed);
                }
            }
        }
        (DecisionKind::Supervision, "fence_and_restart") => {
            if let Some(name) = &child_name
                && let Some(row) = tables.children.get_mut(&(concerns.clone(), name.clone()))
                && row.status == ChildStatus::Lost
            {
                // The fence: reports from the old generation are refused from now on.
                row.generation = row.generation.saturating_add(1);
            }
        }
        _ => {}
    }
    if !concerns.is_root() {
        let mut body = json!({ "decision": id.to_string(), "choice": answer.choice });
        if let (Some(name), Value::Object(map)) = (&child_name, &mut body) {
            map.insert("child_name".to_owned(), json!(name.to_string()));
        }
        tables.accept(
            arrival(
                &concerns,
                Occurrence::Decision {
                    id: id.clone(),
                    event: DecisionEvent::Answered,
                },
                d.about,
                body,
                at,
            ),
            config,
        );
    }
}

fn parse_key(text: &str) -> Option<EffectKey> {
    let (claim, rest) = text.split_once(':')?;
    let (step, index) = rest.split_once('.')?;
    Some(EffectKey {
        claim: claim.parse().ok()?,
        step: step.parse().ok()?,
        index: index.parse().ok()?,
    })
}

/// Every open Decision whose deadline passed takes its safe default, or expires.
pub fn deadlines(tables: &mut Tables, now: u64, config: &Config) {
    let due: Vec<DecisionId> = tables
        .decisions
        .values()
        .filter(|d| d.state == DecisionState::Open && d.deadline.is_some_and(|t| t <= now))
        .map(|d| d.id.clone())
        .collect();
    for id in due {
        let default = tables
            .decisions
            .get(&id)
            .and_then(|d| d.on_deadline.clone());
        let answered = default
            .is_some_and(|c| answer(tables, &id, Stage::Deadline, &c, None, now, config).is_ok());
        if !answered && let Some(d) = tables.decisions.get_mut(&id) {
            d.state = DecisionState::Expired;
            let concerns = d.concerns.clone();
            let about = d.about.clone();
            if !concerns.is_root() {
                tables.accept(
                    arrival(
                        &concerns,
                        Occurrence::Decision {
                            id,
                            event: DecisionEvent::Expired,
                        },
                        about,
                        Value::Null,
                        now,
                    ),
                    config,
                );
            }
        }
    }
}

/// Every due timer delivers one `timer.fired` entry and is removed.
pub fn fire_timers(tables: &mut Tables, now: u64, config: &Config) {
    let due: Vec<((MissionId, String), u64)> = tables
        .timers
        .iter()
        .filter(|(_, due)| **due <= now)
        .map(|(k, d)| (k.clone(), *d))
        .collect();
    for ((mission, key), due) in due {
        tables.timers.remove(&(mission.clone(), key.clone()));
        tables.accept(
            arrival(
                &mission,
                Occurrence::Timer { key, due },
                mission.address(),
                json!({ "due": due }),
                now,
            ),
            config,
        );
    }
}

/// Why a move is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveRefused {
    NoChild,
    SameMission,
    Target,
    NameTaken,
}

/// Moves a session from its mission to another, in one transaction: the parent
/// changes, the `mission.moved` event is logged, the old parent's `planned` effects
/// on the child fail with reason `moved`, and the old parent's fuel reservation for it
/// is settled as the new parent's opens. `child.left` and `child.joined` follow from
/// the router when its cursor reaches the event, after every earlier event.
pub fn move_child(
    tables: &mut Tables,
    child: &ChildRef,
    to: &MissionId,
    at: u64,
    config: &Config,
) -> Result<u64, MoveRefused> {
    let row = tables
        .children
        .values()
        .find(|r| {
            r.child.as_ref() == Some(child) && r.status.live() && r.kind == ChildKind::Session
        })
        .cloned()
        .ok_or(MoveRefused::NoChild)?;
    let from = row.mission.clone();
    if &from == to {
        return Err(MoveRefused::SameMission);
    }
    if tables
        .missions
        .get(to)
        .is_none_or(|r| r.status != Status::Active || r.id.is_root())
    {
        return Err(MoveRefused::Target);
    }
    if tables
        .children
        .contains_key(&(to.clone(), row.name.clone()))
    {
        return Err(MoveRefused::NameTaken);
    }
    let seq = tables.append_log(
        LogKind::Moved {
            child: child.clone(),
            from: from.clone(),
            to: to.clone(),
        },
        Some(child.clone()),
        Some(from.clone()),
        at,
    );
    tables.children.remove(&(from.clone(), row.name.clone()));
    tables.children.insert(
        (to.clone(), row.name.clone()),
        crate::tables::ChildRow {
            mission: to.clone(),
            start_fx: None,
            ..row.clone()
        },
    );
    tables.stays.push(Stay {
        child: child.clone(),
        mission: to.clone(),
        name: row.name.clone(),
        from_seq: seq,
    });
    if config.on(Rule::MoveFailsPlanned) {
        let planned: Vec<EffectKey> = tables
            .effects
            .values()
            .filter(|fx| {
                fx.mission == from
                    && fx.state == EffectState::Planned
                    && fx.intent.target_child() == Some(child)
            })
            .map(|fx| fx.key)
            .collect();
        for key in planned {
            if let Some(fx) = tables.effects.get_mut(&(from.clone(), key)) {
                fx.state = EffectState::Failed;
                fx.reason = Some(Reason::Moved);
            }
            result_entry(tables, &from, key, EffectResult::Failed, at, config);
        }
    }
    let reserved = if config.on(Rule::SettleReservationOnMove) {
        tables.reservations.remove(&(from.clone(), child.clone()))
    } else {
        tables
            .reservations
            .get(&(from.clone(), child.clone()))
            .copied()
    };
    if let Some(amount) = reserved
        && tables.missions.get(to).is_some_and(|r| r.kept)
    {
        tables
            .reservations
            .insert((to.clone(), child.clone()), amount);
    }
    if !config.on(Rule::LeftByRouter) {
        for a in move_entries(seq, child, &from, to, at) {
            let _: Accepted = tables.accept(a, config);
        }
    }
    Ok(seq)
}
