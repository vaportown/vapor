// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The kernel's other transactions: routing the log into mailboxes, starting and
//! settling effects, answering Decisions, firing timers, wrapper reports, the
//! reconciliation of children at start-up, and moving a child between missions.
//! Each checks first and writes after, so a refused one changed nothing, and each
//! that writes a row a step reads raises that mission's revision.

use serde_json::{Value, json};

use crate::decisions::{
    Answer, AnswerRefused, Ask, Asker, Decision, DecisionKind, DecisionState, Stage, check_answer,
    pass,
};
use crate::effects::{Class, EffectState, Outcome, Reason, ResolvedBy, Settle};
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId};
use crate::mailbox::{
    Accepted, Arrival, ChildChange, Control, DecisionEvent, EffectResult, EntryState, Issuer,
    Occurrence, RESERVED_FAMILIES,
};
use crate::tables::{ChildKind, ChildRow, ChildStatus, Clock, LogKind, Status, Stay, Tables};
use crate::{Config, Now, Rule};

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
        issuer: Issuer::kernel(),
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

/// Why a start, a settle, or a report changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NoRow,
    NotPlanned,
    /// A result is already written, or this result may not replace it.
    Settled,
    /// The report's generation is below the row's: the wrapper is fenced and exits.
    Fenced,
    NoChild,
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
    now: Now,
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
    if config.on(Rule::StartChecksParent) {
        let still_ours = if command == crate::effects::Command::SessionStart {
            // A start (or restart) acts on the row it planned, under its minted id.
            tables
                .children
                .values()
                .any(|r| &r.mission == mission && r.start_fx == Some(key))
        } else {
            intent.target_child().is_none_or(|child| {
                tables
                    .parent_of(child)
                    .is_some_and(|r| &r.mission == mission)
            })
        };
        if !still_ours {
            refusal = Some(Reason::Moved);
        }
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
    if config.on(Rule::StartRaises) {
        tables.touch(mission);
    }
    if let Some(reason) = refusal {
        if let Some(row) = tables.effects.get_mut(&(mission.clone(), key)) {
            row.state = EffectState::Failed;
            row.reason = Some(reason.clone());
            row.result = first.map(|f| json!({ "first": f.to_string() }));
        }
        result_entry(tables, mission, key, EffectResult::Failed, now, config);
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

pub(crate) fn result_entry(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    result: EffectResult,
    now: Now,
    config: &Config,
) {
    let Some(row) = tables.effects.get(&(mission.clone(), key)) else {
        return;
    };
    let reason = row
        .reason
        .as_ref()
        .and_then(|r| serde_json::to_value(r).ok());
    let body = json!({
        "key": key.to_string(),
        "command": row.command.name(),
        "reason": reason,
        "result": row.result,
    });
    tables.accept(
        arrival(
            mission,
            Occurrence::Effect { key, result },
            key.address(mission),
            body,
            now.calendar,
        ),
        config,
    );
}

/// Writes an outside or model effect's result, with its entry, in one transaction:
/// from `started` (the executor's answer or the observation at start-up), or from
/// `unknown` by a later exact observation: that it happened, or `failed` only after
/// the fence cancelled the request. A result once written never changes otherwise.
/// An `unknown` result opens the `uncertain_outcome` Decision; an observation that
/// resolves one withdraws it.
pub fn settle(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    result: Settle,
    now: Now,
    config: &Config,
) -> Result<(), Refused> {
    let row = tables
        .effects
        .get(&(mission.clone(), key))
        .ok_or(Refused::NoRow)?;
    let from_unknown = row.state == EffectState::Unknown;
    match (row.state, &result) {
        (EffectState::Started, _)
        | (EffectState::Unknown, Settle::Ok(_) | Settle::Failed(Reason::Cancelled)) => {}
        _ => return Err(Refused::Settled),
    }
    let command = row.command;
    let class = row.class;
    let notify = row.notify;
    let once = row.once.clone();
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
    if config.on(Rule::SettleRaises) {
        tables.touch(mission);
    }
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
                d.reason = Some("observed".to_owned());
            }
        }
    }
    if state == EffectState::Ok && command == crate::effects::Command::SessionStart {
        let session = value
            .as_ref()
            .and_then(|v| v.get("session"))
            .and_then(Value::as_str)
            .and_then(|s| ChildRef::parse(s).ok())
            .unwrap_or_else(|| ChildRef::minted_session(mission, key));
        dispatched(tables, mission, key, &session, 0, config);
    }
    if let Some(entry) = entry {
        result_entry(tables, mission, key, entry, now, config);
    }
    if state == EffectState::Unknown {
        let about = key.address(mission);
        let mut ask = Ask::uncertain_outcome(
            about.clone(),
            command.repeat_safe(),
            once.is_some(),
            now.calendar,
            config,
        );
        // Asked after its mission ended, the question is the person's and a record
        // only: nothing can be started again for an ended mission.
        if config.on(Rule::RetryWithheld)
            && tables
                .missions
                .get(mission)
                .is_none_or(|r| r.status == Status::Ended)
        {
            ask.choices.retain(|c| c.id != "retry");
        }
        let (grants, active) = tables.missions.get(mission).map_or_else(
            || (crate::grants::GrantSet::default(), false),
            |r| (r.held.clone(), r.status == Status::Active),
        );
        let d = Decision::open(
            &about,
            0,
            mission.clone(),
            mission.clone(),
            Asker::Kernel,
            ask,
            &grants,
            active,
        );
        let asked = d.stage != Stage::Person;
        let id = d.id.clone();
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
                    now.calendar,
                ),
                config,
            );
        }
    }
    Ok(())
}

/// The executor wrote a keyed session record for a start. It finds the child row by
/// the child id the start minted, wherever the row is now (under root, if the end's
/// hand-over took it while the start was in flight): the row names the record, the
/// router routes its events to the row's mission from here on, and a kept mission
/// reserves fuel for it. A record other than the minted one is a continuation's.
pub fn dispatched(
    tables: &mut Tables,
    mission: &MissionId,
    key: EffectKey,
    session: &ChildRef,
    reserve: u64,
    config: &Config,
) {
    let minted = ChildRef::minted_session(mission, key);
    let Some(row) = tables
        .parent_of(&minted)
        .filter(|r| r.start_fx == Some(key))
        .cloned()
    else {
        return;
    };
    if tables
        .stays
        .iter()
        .any(|s| &s.child == session && s.mission == row.mission)
    {
        return;
    }
    // A record that is already another row's child is never a second parent's.
    if tables
        .children
        .values()
        .any(|r| &r.child == session && r.status.live() && r.mission != row.mission)
    {
        return;
    }
    let mut after = row.clone();
    if &row.child != session && !config.on(Rule::LogicalChild) {
        // A row keyed by the session record: a continuation is a new row, and its
        // restarts start again from zero.
        after.restarts = 0;
    }
    after.child = session.clone();
    tables.stays.push(Stay {
        child: session.clone(),
        mission: row.mission.clone(),
        name: row.name.clone(),
        from_seq: tables.log.len() as u64 + 1,
    });
    let kept = tables.missions.get(&row.mission).is_some_and(|r| r.kept);
    if kept && reserve > 0 {
        tables
            .reservations
            .insert((row.mission.clone(), session.clone()), reserve);
    }
    if config.on(Rule::DispatchRaises) {
        tables.touch(&row.mission);
    }
    tables.put_child(after);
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
    now: Now,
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
    Ok(tables.append_log(kind, Some(session.clone()), Some(mission), now.calendar))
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
    now: Now,
    config: &Config,
) {
    let Some(row) = tables.children.get(&(mission.clone(), name.clone())) else {
        return;
    };
    // A child still starting has no session to observe: its start's own result
    // settles it.
    if row.kind != ChildKind::Session || !row.status.live() || row.status == ChildStatus::Starting {
        return;
    }
    let generation = row.generation;
    let subject = row.child.to_string();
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
            now.calendar,
        ),
        config,
    );
}

/// The person's answer, from the person's own route: the conditional write at the
/// person stage, and in the same transaction the consequence the kernel owns and the
/// entry that tells the mission it concerns.
pub fn answer_as_person(
    tables: &mut Tables,
    id: &DecisionId,
    choice: &str,
    now: Now,
    config: &Config,
) -> Result<(), AnswerRefused> {
    answer_at(tables, id, Stage::Person, choice, now, config)
}

/// The conditional write at `stage`. For a handler stage, whether the answering
/// mission may decide this kind is read here, at write time, from what it holds; a
/// refused handler-stage answer passes the Decision on, so no rule keeps it from the
/// person.
pub(crate) fn answer_at(
    tables: &mut Tables,
    id: &DecisionId,
    stage: Stage,
    choice: &str,
    now: Now,
    config: &Config,
) -> Result<(), AnswerRefused> {
    let d = tables.decisions.get(id).ok_or(AnswerRefused::NotOffered)?;
    let may_decide = tables
        .missions
        .get(&d.mission)
        .is_some_and(|r| r.held.decides(d.kind))
        || (d.kind == DecisionKind::Question && d.asked_by == Asker::Mission(d.mission.clone()));
    match check_answer(d, stage, choice, may_decide, config) {
        Ok(answer) => {
            write_answer(tables, id, answer, now, config);
            Ok(())
        }
        Err(refused) => {
            let handler_stage = matches!(stage, Stage::Rules | Stage::Program | Stage::Manager);
            if handler_stage
                && config.on(Rule::StagesPass)
                && let Some(d) = tables.decisions.get_mut(id)
                && d.state == DecisionState::Open
                && d.stage == stage
            {
                pass(d);
                let mission = d.mission.clone();
                tables.touch(&mission);
            }
            Err(refused)
        }
    }
}

#[allow(clippy::too_many_lines)]
fn write_answer(tables: &mut Tables, id: &DecisionId, answer: Answer, now: Now, config: &Config) {
    let Some(d) = tables.decisions.get_mut(id) else {
        return;
    };
    d.state = DecisionState::Answered;
    d.answer = Some(answer.clone());
    let d = d.clone();
    let concerns = d.concerns.clone();
    if config.on(Rule::AnswerRaises) {
        tables.touch(&d.mission);
        tables.touch(&concerns);
    }
    let child_name = d
        .about
        .split_once("#child=")
        .and_then(|(_, n)| ChildName::parse(&n.replace("%2F", "/")).ok());
    let issuer = if answer.stage == Stage::Person {
        Issuer::person()
    } else {
        Issuer::kernel()
    };
    match (d.kind, answer.choice.as_str()) {
        (DecisionKind::UncertainOutcome, choice) => {
            let key = d
                .about
                .split_once("#fx=")
                .and_then(|(_, k)| k.parse::<EffectKey>().ok());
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
                    // A retry is a new start under a new key, by whoever answered.
                    let intent = row.intent.clone();
                    tables.accept(
                        Arrival {
                            issuer: issuer.clone(),
                            ..arrival(
                                &concerns,
                                Occurrence::Command {
                                    request: format!("{id}/retry"),
                                },
                                concerns.address(),
                                json!({ "intent": intent }),
                                now.calendar,
                            )
                        },
                        config,
                    );
                }
                if did_not
                    && let Some(child) = tables
                        .children
                        .values()
                        .find(|r| {
                            r.mission == concerns
                                && r.start_fx == Some(key)
                                && r.status == ChildStatus::Starting
                        })
                        .cloned()
                {
                    // The start did not happen: no process carries it.
                    tables.put_child(ChildRow {
                        status: ChildStatus::Exited,
                        exit_reason: Some(Outcome::Failed),
                        ..child
                    });
                }
            }
        }
        (DecisionKind::Supervision, choice) if d.about.contains("#entry=") => {
            // The abort's Decision: the step failed three times on one entry.
            let seq = d
                .about
                .rsplit_once("#entry=")
                .and_then(|(_, s)| s.parse::<u64>().ok());
            if choice == "retry"
                && let Some(seq) = seq
                && let Some(e) = tables.mailbox.get_mut(&seq)
                && e.state == EntryState::Dropped
            {
                e.state = EntryState::Pending;
                e.attempts = 0;
                e.reason = None;
            }
            if matches!(choice, "retry" | "skip_entry")
                && let Some(r) = tables.missions.get_mut(&concerns)
                && r.status == Status::Paused
            {
                r.status = Status::Active;
                r.pause_reason = None;
            }
            if choice == "end" {
                tables.accept(
                    Arrival {
                        issuer: issuer.clone(),
                        ..arrival(
                            &concerns,
                            Occurrence::Control {
                                request: format!("{id}/end"),
                                command: Control::Ending,
                            },
                            concerns.address(),
                            Value::Null,
                            now.calendar,
                        )
                    },
                    config,
                );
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
                now.calendar,
            ),
            config,
        );
    }
}

/// Every open Decision whose deadline (calendar time) passed takes its safe default,
/// or expires.
pub fn deadlines(tables: &mut Tables, now: Now, config: &Config) {
    let due: Vec<DecisionId> = tables
        .decisions
        .values()
        .filter(|d| d.state == DecisionState::Open && d.deadline.is_some_and(|t| t <= now.calendar))
        .map(|d| d.id.clone())
        .collect();
    for id in due {
        let default = tables
            .decisions
            .get(&id)
            .and_then(|d| d.on_deadline.clone());
        let answered = default
            .is_some_and(|c| answer_at(tables, &id, Stage::Deadline, &c, now, config).is_ok());
        if !answered && let Some(d) = tables.decisions.get_mut(&id) {
            d.state = DecisionState::Expired;
            let concerns = d.concerns.clone();
            let about = d.about.clone();
            tables.touch(&concerns);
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
                        now.calendar,
                    ),
                    config,
                );
            }
        }
    }
}

/// Every due timer delivers one `timer.fired` entry and is removed: a kernel timer
/// when its awake time has come, a mission's own when its calendar time has.
pub fn fire_timers(tables: &mut Tables, now: Now, config: &Config) {
    let due: Vec<((MissionId, String), u64)> = tables
        .timers
        .iter()
        .filter(|(_, t)| match t.clock {
            Clock::Awake => t.due <= now.awake,
            Clock::Calendar => t.due <= now.calendar,
        })
        .map(|(k, t)| (k.clone(), t.due))
        .collect();
    for ((mission, key), due) in due {
        tables.timers.remove(&(mission.clone(), key.clone()));
        if config.on(Rule::TimerRaises) {
            tables.touch(&mission);
        }
        tables.accept(
            arrival(
                &mission,
                Occurrence::Timer { key, due },
                mission.address(),
                json!({ "due": due }),
                now.calendar,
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
    /// The child's parent is not the one the move names (`moved`).
    Moved,
    /// The target is not `active` or `paused` (`ending`).
    Ending,
    NameTaken,
}

/// Moves a session from the mission the request names to another, in one
/// transaction: the parent changes, the `mission.moved` event is logged, the old
/// parent's `planned` effects on the child fail with reason `moved`, the old parent's
/// fuel reservation for it is settled as the new parent's opens, and every open
/// Decision about the session under the old parent (except an uncertain outcome,
/// which stays with the effect it is about) is withdrawn and re-opened in the new
/// parent from its first stage. `child.left` and `child.joined` follow from the
/// router when its cursor reaches the event, after every earlier event.
#[allow(clippy::too_many_lines)]
pub fn move_child(
    tables: &mut Tables,
    child: &ChildRef,
    from: &MissionId,
    to: &MissionId,
    now: Now,
    config: &Config,
) -> Result<u64, MoveRefused> {
    let row = tables
        .children
        .values()
        // A child whose start is still in flight has no session to move yet.
        .find(|r| {
            &r.child == child
                && r.status.live()
                && r.status != ChildStatus::Starting
                && r.kind == ChildKind::Session
        })
        .cloned()
        .ok_or(MoveRefused::NoChild)?;
    if config.on(Rule::MoveNamesParent) && &row.mission != from {
        return Err(MoveRefused::Moved);
    }
    let from = row.mission.clone();
    if &from == to {
        return Err(MoveRefused::SameMission);
    }
    if tables
        .missions
        .get(to)
        .is_none_or(|r| !matches!(r.status, Status::Active | Status::Paused) || r.id.is_root())
    {
        return Err(MoveRefused::Ending);
    }
    let target = (to.clone(), row.name.clone());
    let floor = tables.generations.get(&target).copied().unwrap_or(0);
    let floor_taken = config.on(Rule::GenerationFloor) && floor >= row.generation;
    let live_name = config.on(Rule::MoveChecksLiveName)
        && tables
            .children
            .get(&target)
            .is_some_and(|r| r.status.live());
    if live_name || floor_taken {
        return Err(MoveRefused::NameTaken);
    }
    // What the move carries, decided before anything is written: a key the target
    // already holds is refused, never overwritten.
    let carried = if config.on(Rule::MoveCarriesEntries) {
        waiting_about(tables, &row.name, &from, config.on(Rule::MoveCarriesTimers))
    } else {
        Vec::new()
    };
    let armed: Vec<String> = if config.on(Rule::MoveCarriesTimers) {
        tables
            .timers
            .keys()
            .filter(|(m, k)| m == &from && crate::step::timer_about(k, &row.name))
            .map(|(_, k)| k.clone())
            .collect()
    } else {
        Vec::new()
    };
    let collides = carried.iter().any(|seq| {
        tables
            .mailbox
            .get(seq)
            .is_some_and(|e| tables.keys.contains_key(&(to.clone(), e.key.clone())))
    }) || armed
        .iter()
        .any(|k| tables.timers.contains_key(&(to.clone(), k.clone())));
    if collides {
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
        now.calendar,
    );
    tables.children.remove(&(from.clone(), row.name.clone()));
    tables.put_child(ChildRow {
        mission: to.clone(),
        start_fx: None,
        ..row.clone()
    });
    let carries = config.on(Rule::MoveCarriesEntries);
    // The stay in the target begins at the child's first event the router has not
    // passed (at the latest the move's own), so every event not yet routed goes
    // to the mission that now holds the child.
    let from_seq = if carries {
        first_unrouted(tables, child).unwrap_or(seq)
    } else {
        seq
    };
    // Pushed last, this stay wins a tie with an earlier stay at the same boundary.
    tables.stays.push(Stay {
        child: child.clone(),
        mission: to.clone(),
        name: row.name.clone(),
        from_seq,
    });
    carry_entries(tables, carried, &from, to);
    for key in armed {
        if let Some(timer) = tables.timers.remove(&(from.clone(), key.clone())) {
            tables.timers.insert((to.clone(), key), timer);
        }
    }
    if config.on(Rule::MoveRaisesSource) {
        tables.touch(&from);
    }
    if config.on(Rule::MoveRaisesTarget) {
        tables.touch(to);
    }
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
            result_entry(tables, &from, key, EffectResult::Failed, now, config);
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
    follow_decisions(tables, child, &row.name, &from, to, now, config);
    if !config.on(Rule::LeftByRouter) {
        for a in move_entries(seq, child, &from, to, now.calendar) {
            let _: Accepted = tables.accept(a, config);
        }
    }
    Ok(seq)
}

/// The sequence of the child's first logged event the router has not passed.
fn first_unrouted(tables: &Tables, child: &ChildRef) -> Option<u64> {
    let start = usize::try_from(tables.cursor).unwrap_or(usize::MAX);
    tables
        .log
        .iter()
        .skip(start)
        .find(|e| e.session.as_ref() == Some(child))
        .map(|e| e.seq)
}

/// The child's pending and held entries in `from`: those about it by name, and,
/// with `timers`, the kernel timers about it that fired and wait. In arrival order,
/// which is log order for what the router wrote.
fn waiting_about(tables: &Tables, name: &ChildName, from: &MissionId, timers: bool) -> Vec<u64> {
    tables
        .mailbox
        .values()
        .filter(|e| {
            &e.mission == from
                && matches!(e.state, EntryState::Pending | EntryState::Held)
                && (matches!(&e.occurrence, Occurrence::Child { name: n, .. } if n == name)
                    || e.held_by.as_ref() == Some(name)
                    || (timers
                        && matches!(&e.occurrence, Occurrence::Timer { key, .. }
                            if crate::step::timer_about(key, name))))
        })
        .map(|e| e.seq)
        .collect()
}

/// Moves the child's pending and held entries from the old mission to the target,
/// as the hand-over to root does. Each keeps its key, generation, and log sequence.
/// The router writes entries in log order, so arrival order is log order; the
/// carried entries are laid over their own consumption slots in that order, and the
/// target steps them before anything about the child that arrives after the move.
fn carry_entries(tables: &mut Tables, carried: Vec<u64>, from: &MissionId, to: &MissionId) {
    let mut slots: Vec<u64> = carried
        .iter()
        .filter_map(|seq| tables.mailbox.get(seq).map(|e| e.ready))
        .collect();
    slots.sort_unstable();
    for (seq, ready) in carried.into_iter().zip(slots) {
        if let Some(e) = tables.mailbox.get_mut(&seq) {
            tables.keys.remove(&(from.clone(), e.key.clone()));
            e.mission = to.clone();
            e.ready = ready;
            let taken = tables.keys.insert((to.clone(), e.key.clone()), seq);
            debug_assert!(taken.is_none(), "a carried key replaced one in the target");
        }
    }
}

/// The Decisions about a moved session follow it: withdrawn under the old parent,
/// re-opened under the new one with the same request and the next re-open count.
fn follow_decisions(
    tables: &mut Tables,
    child: &ChildRef,
    name: &ChildName,
    from: &MissionId,
    to: &MissionId,
    now: Now,
    config: &Config,
) {
    let old_about = format!("{}#child={}", from.address(), name.fragment());
    let moving: Vec<Decision> = tables
        .decisions
        .values()
        .filter(|d| {
            d.state == DecisionState::Open
                && &d.concerns == from
                && d.kind != DecisionKind::UncertainOutcome
                && (d.about == child.to_string() || d.about == old_about)
        })
        .cloned()
        .collect();
    let (grants, active) = tables.missions.get(to).map_or_else(
        || (crate::grants::GrantSet::default(), false),
        |r| (r.held.clone(), r.status == Status::Active),
    );
    for old in moving {
        if let Some(d) = tables.decisions.get_mut(&old.id) {
            d.state = DecisionState::Withdrawn;
            d.reason = Some("moved".to_owned());
        }
        let about = if old.about == old_about {
            format!("{}#child={}", to.address(), name.fragment())
        } else {
            old.about.clone()
        };
        let asked_by = match &old.asked_by {
            Asker::Mission(m) if m == from => Asker::Mission(to.clone()),
            other => other.clone(),
        };
        // A Decision the mission's own stages answered moves to the new mission's; one
        // that was the person's (asked of root) stays the person's.
        let answering = if old.mission.is_root() {
            MissionId::root()
        } else {
            to.clone()
        };
        let reopened = Decision::open(
            &old.request,
            old.reopen.saturating_add(1),
            answering,
            to.clone(),
            asked_by,
            Ask {
                kind: old.kind,
                about: about.clone(),
                choices: old.choices.clone(),
                stages: old.stages.clone(),
                deadline: old.deadline,
                on_deadline: old.on_deadline.clone(),
            },
            &grants,
            active,
        );
        let asked = reopened.stage != Stage::Person;
        let id = reopened.id.clone();
        tables.decisions.insert(id.clone(), reopened);
        if asked {
            tables.accept(
                arrival(
                    to,
                    Occurrence::Decision {
                        id,
                        event: DecisionEvent::Asked,
                    },
                    about,
                    Value::Null,
                    now.calendar,
                ),
                config,
            );
        }
    }
}
