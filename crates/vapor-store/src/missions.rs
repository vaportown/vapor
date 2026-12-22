// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local Mission scheduling and fuel accounting.
mod checkpoint_reminder;
pub mod edit;
pub use checkpoint_reminder::{ReminderCheck, ReminderStep};
pub use record::{
    FIRST_CHECK_SECS, MAX_WORKERS, Managed, MissionEdit, MissionStep, NewEntry, NewMission,
    NewQuestion,
};
pub(crate) use record::{of_session, settled};
mod fuel_pool;
mod question;
mod record;
pub(crate) mod request_wait;
mod settlement;
use super::{SqlVal, SqliteConn, VaporStore};
use crate::sqlite_ffi::SqlRow;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use vapor_proto::missions::*;

const DAY: i128 = 86_400;
const MAX_CLOCK: u64 = i64::MAX as u64;
const MAX_PAGE: usize = 256;
const DUE: &str = "SELECT data FROM mission_records WHERE host=?1 AND due IS NOT NULL AND due<=?2 ORDER BY due,id LIMIT 1";
// save() sets waiting_question only for an eligible, unconsumed question.
// Look up only that question in the guarded answer view. A left join can
// materialize the whole Forum even when reading a single Mission.
const MISSION_READ: &str = "SELECT m.data,
    CASE WHEN json_extract(m.data,'$.mission.brief.wake.kind')='event' THEN EXISTS(
        SELECT 1 FROM _vapor_mission_mailboxes b WHERE b.key=json_extract(m.data,'$.mission.brief.wake.key') AND b.host=m.host
        AND b.mission=m.id AND b.generation=json_extract(m.data,'$.brief_generation')
        AND b.reason IN ('answered','expired'))
    WHEN m.waiting_question IS NULL THEN 0
    ELSE EXISTS(
        SELECT 1 FROM _vapor_mission_answers q WHERE q.id=m.waiting_question
        AND q.project=m.project AND q.answer IS NOT NULL) END,
    (SELECT summary FROM _vapor_mission_summaries WHERE mission=m.id AND host=m.host)
    FROM mission_records AS m";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredMissionRun {
    pub run: MissionRun,
    pub admission: Mission,
    pub launch_claimed: bool,
    pub checkpoint: Option<MissionCheckpoint>,
    pub estimated_settlement: bool,
    pub retry_count: u32,
    pub retry_at_secs: u64,
    pub actual_microfuel: Option<i64>,
    // The live meter's durable stop is retired when a final price arrives.
    // This is local accounting evidence, never an instruction to a wrapper.
    #[serde(skip)]
    pub fuel_stop_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_basis: Option<String>,
}

/// Trail's measured charge and the catalog it used. Earlier Trail versions
/// supplied only the charge, so that catalog remains unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasuredFuel {
    microfuel: i64,
    price_basis: Option<String>,
}

impl MeasuredFuel {
    pub fn amount(&self) -> u64 {
        // The constructor rejects negative receipts.
        self.microfuel as u64
    }

    /// Accept catalog identifiers as opaque, printable names across Trail versions.
    pub fn new(microfuel: i64, price_basis: Option<String>) -> Result<Self, String> {
        if microfuel < 0 {
            return Err("negative Mission usage".into());
        }
        if price_basis.as_ref().is_some_and(|id| {
            id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err("invalid Mission price basis".into());
        }
        Ok(Self {
            microfuel,
            price_basis,
        })
    }
}

pub(crate) fn migrate_price_basis(conn: &SqliteConn) -> Result<(), String> {
    if conn
        .query(
            "SELECT 1 FROM pragma_table_info('mission_runs') WHERE name='price_basis'",
            &[],
        )?
        .is_empty()
    {
        // Another host process may open the same store between the query and ALTER.
        match conn.exec_batch("ALTER TABLE mission_runs ADD COLUMN price_basis TEXT CHECK(price_basis IS NULL OR actual IS NOT NULL)") {
            Err(error) if error.contains("duplicate column") => {}
            other => other?,
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Ledger {
    mission: Mission,
    accrued_at: u64,
    // Numerator remaining after dividing daily_microfuel * elapsed by DAY.
    remainder: i64,
    brief_generation: u64,
    // During a reservation, track the balance that would exist without its debit.
    // A refund restores at most those savings, including explicit owner grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refundable_balance: Option<(i64, i64)>,
}

fn encode<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}
fn decode<T: DeserializeOwned>(json: &str) -> Result<T, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}
fn validate_id(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err("invalid Mission identifier".into());
    }
    Ok(())
}
fn validate_mission_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 128
        || matches!(id, "commands" | "runs")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid Mission ID".into());
    }
    Ok(())
}
fn validate_time(value: u64) -> Result<(), String> {
    if value > MAX_CLOCK {
        return Err("Mission time out of range".into());
    }
    Ok(())
}
fn validate_event_component(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
    {
        return Err("invalid Mission event key or ID".into());
    }
    Ok(())
}

fn validate_wake(wake: &MissionWake) -> Result<(), String> {
    match wake {
        MissionWake::Manual => Ok(()),
        MissionWake::Event { key } => validate_event_component(key),
        MissionWake::Question { question_id } => validate_id(question_id),
        MissionWake::At { at_secs } => validate_time(*at_secs),
        MissionWake::Interval {
            every_secs,
            next_at_secs,
        } if *every_secs > 0 && *every_secs <= MAX_CLOCK => validate_time(*next_at_secs),
        MissionWake::Interval { .. } => Err("invalid Mission interval".into()),
    }
}
fn validate_brief(brief: &MissionBrief) -> Result<(), String> {
    validate_id(&brief.project)?;
    if let Some(id) = &brief.source_task_id {
        validate_id(id)?;
    }
    if brief.spare_capacity.as_ref().is_some_and(|c| {
        c.interactive_reserve_microfuel < 0
            || c.within_secs == 0
            || c.within_secs > 7 * 86400
            || brief
                .estimate_microfuel
                .checked_add(c.interactive_reserve_microfuel)
                .is_none_or(|n| n > 1_i64 << 52)
    }) {
        return Err(
            "Choose a valid interactive fuel reserve and a reset window of up to seven days".into(),
        );
    }
    if brief.project == "*"
        || brief.title.trim().is_empty()
        || brief.title.len() > 1024
        || brief.instructions.trim().is_empty()
        || brief.instructions.len() > 65536
        || brief.cwd.len() > 4096
        || !std::path::Path::new(&brief.cwd).is_absolute()
        || brief.cwd.contains('\0')
        || brief.daily_microfuel < 0
        || brief.estimate_microfuel <= 0
        || brief.estimate_microfuel > brief.capacity_microfuel
    {
        return Err("invalid Mission brief".into());
    }
    if brief.wake.is_mailbox() {
        return Err("only the originating pass can checkpoint a Mission mailbox wait".into());
    }
    validate_wake(&brief.wake)
}
fn accrue_balance(balance: i64, remainder: i64, elapsed: u64, brief: &MissionBrief) -> (i64, i64) {
    // Explicit owner grants can exceed the savings cap.
    if balance >= brief.capacity_microfuel {
        return (balance, 0);
    }
    let total = i128::from(elapsed) * i128::from(brief.daily_microfuel) + i128::from(remainder);
    let value = i128::from(balance) + total / DAY;
    if value >= i128::from(brief.capacity_microfuel) {
        (brief.capacity_microfuel, 0)
    } else {
        (value as i64, (total % DAY) as i64)
    }
}
impl Ledger {
    fn accrue(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.accrued_at);
        self.accrued_at = self.accrued_at.max(now);
        let b = &self.mission.brief;
        (self.mission.balance_microfuel, self.remainder) =
            accrue_balance(self.mission.balance_microfuel, self.remainder, elapsed, b);
        if let Some((balance, remainder)) = self.refundable_balance {
            self.refundable_balance = Some(accrue_balance(balance, remainder, elapsed, b));
        }
    }

    fn affordable_at(&self) -> Option<u64> {
        let b = &self.mission.brief;
        let need = i128::from(b.estimate_microfuel) - i128::from(self.mission.balance_microfuel);
        if need <= 0 {
            return Some(0);
        }
        if b.daily_microfuel == 0 {
            return None;
        }
        let rate = i128::from(b.daily_microfuel);
        let wait = (need * DAY - i128::from(self.remainder) + rate - 1) / rate;
        u64::try_from(i128::from(self.accrued_at) + wait)
            .ok()
            .filter(|t| *t <= MAX_CLOCK)
    }
    fn save(&self, db: &SqliteConn) -> Result<(), String> {
        let m = &self.mission;
        let eligible = m.status == MissionStatus::Active && m.active_run_id.is_none();
        let affordable = self.affordable_at().filter(|_| eligible);
        let mut waiting = None;
        let reason = if m.pending_wake {
            Some(0)
        } else {
            match &m.brief.wake {
                MissionWake::Event { key } if key.starts_with(request_wait::PREFIX) && eligible => {
                    request_wait::ready(db, self, key)?.then_some(0)
                }
                MissionWake::Manual | MissionWake::Event { .. } => None,
                MissionWake::At { at_secs } => Some(*at_secs),
                MissionWake::Interval { next_at_secs, .. } => Some(*next_at_secs),
                MissionWake::Question { question_id } => {
                    if eligible && !used_question(db, &m.id, question_id)? {
                        waiting = Some(question_id.clone());
                        answered(db, &m.brief.project, question_id)?.then_some(0)
                    } else {
                        None
                    }
                }
            }
        };
        let due = reason.zip(affordable).map(|(a, b)| a.max(b));
        let sql = "INSERT INTO mission_records(id,host,project,data,due,affordable_at,waiting_question)
            VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO UPDATE SET project=excluded.project,data=excluded.data,
            due=excluded.due,affordable_at=excluded.affordable_at,waiting_question=excluded.waiting_question";
        db.execute(
            sql,
            &[
                m.id.as_str().into(),
                m.host.as_str().into(),
                m.brief.project.as_str().into(),
                encode(self)?.into(),
                due.map_or(SqlVal::Null, Into::into),
                affordable.map_or(SqlVal::Null, Into::into),
                waiting.into(),
            ],
        )?;
        Ok(())
    }
}
fn answered(db: &SqliteConn, project: &str, question: &str) -> Result<bool, String> {
    let sql = "SELECT 1 FROM _vapor_mission_answers WHERE id=?1 AND project=?2";
    let rows = db.query(sql, &[question.into(), project.into()])?;
    Ok(!rows.is_empty())
}
fn used_question(db: &SqliteConn, mission: &str, question: &str) -> Result<bool, String> {
    Ok(!db
        .query(
            "SELECT 1 FROM mission_question_receipts WHERE mission_id=?1 AND question=?2",
            &[mission.into(), question.into()],
        )?
        .is_empty())
}
fn get(db: &SqliteConn, host: &str, id: &str, now: u64) -> Result<Option<Ledger>, String> {
    validate_time(now)?;
    let Some(row) = db
        .query(
            "SELECT data FROM mission_records WHERE host=?1 AND id=?2",
            &[host.into(), id.into()],
        )?
        .pop()
    else {
        return Ok(None);
    };
    let mut state: Ledger = decode(&row.get_string(0))?;
    state.accrue(now);
    Ok(Some(state))
}

fn project_mission(row: &SqlRow, now: u64) -> Result<Mission, String> {
    let mut state: Ledger = decode(&row.get_string(0))?;
    state.accrue(now);
    let mut mission = state.mission;
    mission.last_summary = row.get_opt_string(2);
    if mission.status == MissionStatus::Active && mission.active_run_id.is_none() {
        mission.pending_wake |= match mission.brief.wake {
            MissionWake::At { at_secs } => at_secs <= now,
            MissionWake::Interval { next_at_secs, .. } => next_at_secs <= now,
            MissionWake::Question { .. } => row.get_i64(1) != 0,
            MissionWake::Event { ref key } if key.starts_with(request_wait::PREFIX) => {
                row.get_i64(1) != 0
            }
            MissionWake::Manual | MissionWake::Event { .. } => false,
        };
    }
    Ok(mission)
}

fn require(db: &SqliteConn, host: &str, id: &str, now: u64) -> Result<Ledger, String> {
    get(db, host, id, now)?.ok_or_else(|| "Mission not found on this host".into())
}
fn interval_after(first: u64, every: u64, now: u64) -> MissionWake {
    // The last representable occurrence is still work. Beyond SQLite's
    // timestamp range there is no next deadline for this schedule.
    if every == 0 {
        return MissionWake::Manual;
    }
    let elapsed = u128::from(now.saturating_sub(first));
    let every_wide = u128::from(every);
    let next = u128::from(first) + (elapsed / every_wide + 1) * every_wide;
    if next > u128::from(MAX_CLOCK) {
        return MissionWake::Manual;
    }
    MissionWake::Interval {
        every_secs: every,
        next_at_secs: next as u64,
    }
}

fn command_replay(
    db: &SqliteConn,
    host: &str,
    cmd: &MissionCommand,
    payload: &str,
) -> Result<Option<Mission>, String> {
    let previous = db.query(
        "SELECT command,response FROM mission_commands WHERE host=?1 AND request_id=?2",
        &[host.into(), cmd.request_id.as_str().into()],
    )?;
    let Some(row) = previous.first() else {
        return Ok(None);
    };
    if row.get_string(0) != payload {
        return Err("Mission request ID reused with different command".into());
    }
    decode(&row.get_string(1)).map(Some)
}

fn apply_command(
    db: &SqliteConn,
    host: &str,
    cmd: &MissionCommand,
    request: String,
    now: u64,
) -> Result<Mission, String> {
    if let Some(previous) = command_replay(db, host, cmd, &request)? {
        return Ok(previous);
    }
    let mut ledger = if let MissionAction::Create { brief } = &cmd.action {
        validate_brief(brief)?;
        if cmd.expected_revision != 0
            || !db
                .query(
                    "SELECT 1 FROM mission_records WHERE id=?1",
                    &[cmd.mission_id.as_str().into()],
                )?
                .is_empty()
        {
            return Err("Mission already exists or revision conflict".into());
        }
        Ledger {
            mission: Mission {
                id: cmd.mission_id.clone(),
                host: host.into(),
                revision: 0,
                status: MissionStatus::Active,
                brief: brief.clone(),
                funding_pool: None,
                balance_microfuel: brief.capacity_microfuel,
                goals: Vec::new(),
                last_result: None,
                last_summary: None,
                active_run_id: None,
                pending_wake: false,
                pending_event: None,
                next_work_class: None,
            },
            accrued_at: now,
            remainder: 0,
            brief_generation: 0,
            refundable_balance: None,
        }
    } else {
        let mut ledger = require(db, host, &cmd.mission_id, now)?;
        let mission = &mut ledger.mission;
        if let MissionAction::Signal { key, event_id } = &cmd.action {
            validate_event_component(key)?;
            if key.starts_with(request_wait::PREFIX) {
                return Err("a Mission mailbox wakes only on its recorded disposition".into());
            }
            validate_event_component(event_id)?;
            if let Some(row) = db.query("SELECT event_key FROM mission_event_receipts WHERE mission_id=?1 AND event_id=?2", &[mission.id.as_str().into(),event_id.as_str().into()])?.first() {
                if row.get_string(0) != *key { return Err("Mission event ID reused under another key".into()) }
                return record_command(db,host,cmd,&request,mission);
            }
        }
        if mission.revision != cmd.expected_revision || mission.status == MissionStatus::Ended {
            return Err("Mission revision or lifecycle conflict".into());
        }
        // A reserved pass has a snapshot of the old capacity policy. Reconsider it
        // under the new policy before launch while preserving its reason to wake.
        let capacity_changed = match &cmd.action {
            MissionAction::DisableSpareCapacity => mission.brief.spare_capacity.is_some(),
            MissionAction::Edit { brief } => {
                brief.spare_capacity.is_some()
                    && brief.spare_capacity != mission.brief.spare_capacity
            }
            _ => false,
        };
        let retires_wait = matches!(cmd.action, MissionAction::Edit { .. } | MissionAction::End);
        if retires_wait {
            request_wait::withdraw(db, &ledger, now)?;
        }
        let retires_reservation = retires_wait
            && request_wait::reserved_continuation(
                db,
                host,
                ledger.mission.active_run_id.as_deref(),
            )?;
        if capacity_changed || retires_reservation {
            release_unclaimed(db, host, &mut ledger)?;
            if retires_reservation {
                ledger.mission.pending_wake = false;
                ledger.mission.pending_event = None;
            }
        }
        let mission = &mut ledger.mission;
        match &cmd.action {
            MissionAction::Edit { brief } => {
                let mut brief = brief.clone();
                if brief.spare_capacity.is_none() {
                    brief.spare_capacity = mission.brief.spare_capacity.clone();
                }
                validate_brief(&brief)?;
                if brief.project != mission.brief.project {
                    return Err("Mission project is immutable".into());
                }
                if mission.funding_pool.is_some()
                    && brief.daily_microfuel != mission.brief.daily_microfuel
                {
                    return Err(
                        "Edit the shared fuel pool to change this Mission's daily allowance".into(),
                    );
                }
                if brief.source_task_id.is_some()
                    && brief.source_task_id != mission.brief.source_task_id
                {
                    return Err("The Mission's source session is immutable".into());
                }
                let source = mission.brief.source_task_id.clone();
                mission.brief = brief;
                mission.brief.source_task_id = source;
                mission.next_work_class = None;
                ledger.brief_generation += 1;
                settlement::policy(db, &ledger)?;
            }
            MissionAction::Pause | MissionAction::End => {
                mission.status = if cmd.action == MissionAction::Pause {
                    MissionStatus::Paused
                } else {
                    MissionStatus::Ended
                };
                if mission.status == MissionStatus::Ended {
                    mission.pending_wake = false;
                    mission.pending_event = None;
                }
                release_unclaimed(db, host, &mut ledger)?;
            }
            MissionAction::DisableSpareCapacity => mission.brief.spare_capacity = None,
            MissionAction::Resume => mission.status = MissionStatus::Active,
            MissionAction::Wake if mission.brief.wake.is_mailbox() => {
                return Err(
                    "this Mission is waiting for its mailbox; edit the brief to retire the request"
                        .into(),
                );
            }
            MissionAction::Wake => mission.pending_wake = true,
            MissionAction::Signal { key, event_id } => {
                if !matches!(&mission.brief.wake, MissionWake::Event{key: waiting} if waiting == key)
                {
                    return Err("Mission is not waiting for this event key".into());
                }
                db.execute("INSERT INTO mission_event_receipts(mission_id,event_id,event_key) VALUES(?1,?2,?3)", &[mission.id.as_str().into(),event_id.as_str().into(),key.as_str().into()])?;
                mission.pending_event = Some(MissionEvent {
                    key: key.clone(),
                    event_id: event_id.clone(),
                });
                mission.pending_wake = true;
            }
            MissionAction::Grant { microfuel } if *microfuel > 0 => {
                settlement::record(
                    db,
                    &mission.id,
                    ledger.accrued_at,
                    &settlement::Entry::Grant(*microfuel),
                    None,
                )?;
                ledger.grant(*microfuel)?;
            }
            _ => return Err("invalid Mission command".into()),
        }
        ledger
    };
    ledger.mission.revision += 1;
    ledger.save(db)?;
    record_command(db, host, cmd, &request, &ledger.mission)
}

fn record_command(
    db: &SqliteConn,
    host: &str,
    cmd: &MissionCommand,
    request: &str,
    mission: &Mission,
) -> Result<Mission, String> {
    db.execute(
        "INSERT INTO mission_commands(host,request_id,command,response) VALUES(?1,?2,?3,?4)",
        &[
            host.into(),
            cmd.request_id.as_str().into(),
            request.into(),
            encode(mission)?.into(),
        ],
    )?;
    Ok(mission.clone())
}

// The command and claim share an immediate transaction. After claim, the
// process may already exist even if Rex has not acknowledged it.
fn release_unclaimed(db: &SqliteConn, host: &str, ledger: &mut Ledger) -> Result<(), String> {
    let mission = &mut ledger.mission;
    let Some(id) = mission.active_run_id.as_deref() else {
        return Ok(());
    };
    let row = run_row(db, host, id)?.ok_or("missing active Mission run")?;
    if row.get_i64(4) != 0 || row.get_i64(6) != 0 {
        return Ok(());
    }
    let record = run_value(&row)?;
    if mission.status != MissionStatus::Ended {
        mission.pending_wake = true;
        if ledger.brief_generation == row.get_u64(8) {
            if mission.pending_event.is_none() {
                mission.pending_event = record.admission.pending_event;
            }
            mission.next_work_class = record.admission.next_work_class;
            if let MissionWake::Question { question_id } = &record.admission.brief.wake {
                db.execute(
                    "DELETE FROM mission_question_receipts WHERE mission_id=?1 AND question=?2",
                    &[mission.id.as_str().into(), question_id.as_str().into()],
                )?;
            }
            mission.brief.wake = record.admission.brief.wake;
        }
    }
    settlement::record(
        db,
        &mission.id,
        ledger.accrued_at,
        &settlement::Entry::Finish(record.run.reserved_microfuel),
        Some(id),
    )?;
    if let Some((balance, remainder)) = ledger.refundable_balance.take() {
        mission.balance_microfuel = balance;
        ledger.remainder = remainder;
    } else {
        // A legacy in-flight run predates the recorded savings ceiling.
        mission.balance_microfuel = mission
            .balance_microfuel
            .checked_add(record.run.reserved_microfuel)
            .ok_or("Mission balance overflow")?;
    }
    db.execute(
        "DELETE FROM mission_capacity_holds WHERE run_id=?1",
        &[id.into()],
    )?;
    db.execute("UPDATE mission_runs SET actual=0,settled=1,retry_at=0,retry_count=0 WHERE id=?1 AND host=?2 AND launch_claimed=0 AND settled=0", &[id.into(),host.into()])?;
    mission.active_run_id = None;
    Ok(())
}

// The wait is durable even if an upload choice committed in another process
// or the first attempt to reschedule a Mission could not read the answer.
fn parked_question(db: &SqliteConn, host: &str) -> Result<bool, String> {
    Ok(!db
        .query_cached(
            "SELECT 1 FROM mission_records INDEXED BY mission_question
         WHERE waiting_question IS NOT NULL AND host=?1 AND due IS NULL
           AND affordable_at IS NOT NULL LIMIT 1",
            &[host.into()],
        )?
        .is_empty())
}

fn admit(db: &SqliteConn, host: &str, now: u64) -> Result<Option<MissionRun>, String> {
    let Some(row) = db.query(DUE, &[host.into(), now.into()])?.pop() else {
        return Ok(None);
    };
    let mut ledger: Ledger = decode(&row.get_string(0))?;
    ledger.accrue(now);
    if let MissionWake::Event { key } = &ledger.mission.brief.wake
        && key.starts_with(request_wait::PREFIX)
        && !request_wait::ready(db, &ledger, key)?
    {
        ledger.mission.pending_wake = false;
        ledger.save(db)?;
        return Ok(None);
    }
    let admission = encode(&ledger.mission)?;
    let mission = &mut ledger.mission;
    if mission.status != MissionStatus::Active
        || mission.active_run_id.is_some()
        || mission.balance_microfuel < mission.brief.estimate_microfuel
    {
        return Err("Mission admission invariant failed".into());
    }
    match mission.brief.wake.clone() {
        MissionWake::Event { key } if key.starts_with(request_wait::PREFIX) => {
            mission.brief.wake = MissionWake::Manual;
        }
        MissionWake::At { at_secs } if at_secs <= now => mission.brief.wake = MissionWake::Manual,
        MissionWake::Interval {
            every_secs,
            next_at_secs,
        } if next_at_secs <= now => {
            mission.brief.wake = interval_after(next_at_secs, every_secs, now);
        }
        MissionWake::Question { question_id }
            if answered(db, &mission.brief.project, &question_id)? =>
        {
            db.execute(
                "INSERT OR IGNORE INTO mission_question_receipts(mission_id,question) VALUES(?1,?2)",
                &[mission.id.as_str().into(), question_id.into()],
            )?;
            mission.brief.wake = MissionWake::Manual;
        }
        MissionWake::Question { .. } if !mission.pending_wake => {
            ledger.save(db)?;
            return Ok(None);
        }
        _ => {}
    }
    let id = db.query("SELECT 'mission-' || lower(hex(randomblob(16)))", &[])?[0].get_string(0);
    let run = MissionRun {
        id,
        mission_id: mission.id.clone(),
        reserved_microfuel: mission.brief.estimate_microfuel,
        started_at_secs: now,
    };
    db.execute(
        "INSERT INTO mission_runs(id,host,mission_id,reserve,started,brief_generation,admission)
        VALUES(?1,?2,?3,?4,?5,?6,?7)",
        &[
            run.id.as_str().into(),
            host.into(),
            mission.id.as_str().into(),
            run.reserved_microfuel.into(),
            now.into(),
            ledger.brief_generation.into(),
            admission.into(),
        ],
    )?;
    mission.active_run_id = Some(run.id.clone());
    mission.pending_wake = false;
    mission.pending_event = None;
    mission.next_work_class = None;
    settlement::record(
        db,
        &mission.id,
        ledger.accrued_at,
        &settlement::Entry::Reserve(run.reserved_microfuel),
        None,
    )?;
    mission.revision += 1;
    ledger.reserve(run.reserved_microfuel)?;
    ledger.save(db)?;
    Ok(Some(run))
}

impl VaporStore {
    pub fn mission_question_answer(
        &self,
        project: &str,
        id: &str,
    ) -> Result<Option<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT answer FROM _vapor_mission_answers WHERE project=?1 AND id=?2",
                &[project.into(), id.into()],
            )?
            .first()
            .and_then(|r| r.get_opt_string(0)))
    }
    pub fn mission_command(
        &self,
        host: &str,
        cmd: &MissionCommand,
        now: u64,
    ) -> Result<Mission, String> {
        self.mission_command_with_cwd(host, cmd, None, now)
    }

    pub fn mission_command_replay(
        &self,
        host: &str,
        cmd: &MissionCommand,
    ) -> Result<Option<Mission>, String> {
        if host != cmd.host {
            return Err("Mission command targets another host".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission command targets another host".into());
        }
        command_replay(&guard.conn, host, cmd, &encode(cmd)?)
    }

    pub fn mission_command_with_cwd(
        &self,
        host: &str,
        cmd: &MissionCommand,
        verified_cwd: Option<&str>,
        now: u64,
    ) -> Result<Mission, String> {
        validate_time(now)?;
        validate_id(host)?;
        validate_mission_id(&cmd.mission_id)?;
        validate_id(&cmd.request_id)?;
        if host != cmd.host {
            return Err("Mission command targets another host".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission command targets another host".into());
        }
        let request = encode(cmd)?;
        let mut normalized = cmd.clone();
        if let Some(cwd) = verified_cwd
            && let MissionAction::Create { brief } | MissionAction::Edit { brief } =
                &mut normalized.action
        {
            brief.cwd = cwd.to_owned();
        }
        guard
            .conn
            .with_tx(|db| apply_command(db, host, &normalized, request, now))
    }

    pub fn mission(&self, host: &str, id: &str, now: u64) -> Result<Option<Mission>, String> {
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sql = format!("{MISSION_READ} WHERE m.host=?1 AND m.id=?2");
        guard
            .conn
            .query_cached(&sql, &[host.into(), id.into()])?
            .first()
            .map(|row| project_mission(row, now))
            .transpose()
    }
    pub fn missions(
        &self,
        host: &str,
        after: Option<&str>,
        limit: usize,
        now: u64,
    ) -> Result<Vec<Mission>, String> {
        if let Some(cursor) = after {
            validate_mission_id(cursor)?;
        }
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sql = format!("{MISSION_READ} WHERE m.host=?1 AND m.id>?2 ORDER BY m.id LIMIT ?3");
        guard
            .conn
            .query_cached(
                &sql,
                &[host.into(), after.unwrap_or("").into(), page_limit(limit)?],
            )?
            .iter()
            .map(|row| project_mission(row, now))
            .collect()
    }
    pub fn mission_next_due(&self, host: &str) -> Result<Option<u64>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sql = "SELECT due FROM mission_records WHERE host=?1 AND due IS NOT NULL ORDER BY due,id LIMIT 1";
        let rows = guard.conn.query(sql, &[host.into()])?;
        Ok(rows.first().map(|row| row.get_u64(0)))
    }

    /// A waiting Forum answer can become local without a notification.
    pub fn mission_waiting_for_answer(&self, host: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        parked_question(&guard.conn, host)
    }

    pub fn mission_admit(&self, host: &str, now: u64) -> Result<Option<MissionRun>, String> {
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Ok(None);
        }
        if parked_question(&guard.conn, host)? {
            // A damaged answer must not prevent other due Missions from running.
            // Admission checks the selected answer again in its own transaction.
            let _ = crate::forum_answers::wake_local(&guard.conn, host);
        }
        guard.conn.with_tx(|db| admit(db, host, now))
    }
    /// Refund only after the host has durably fenced this pass's unstarted
    /// wrapper. Reset the launch claim and return fuel in one transaction.
    pub fn mission_refund_fenced_launch(
        &self,
        host: &str,
        pass: &MissionRun,
        now: u64,
    ) -> Result<(), String> {
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission recovery targets another host".into());
        }
        guard.conn.with_tx(|db| {
            let mut ledger = require(db, host, &pass.mission_id, now)?;
            if ledger.mission.active_run_id.as_deref() != Some(&pass.id) {
                return Ok(());
            }
            let count = db.execute("UPDATE mission_runs SET launch_claimed=0 WHERE host=?1 AND id=?2 AND mission_id=?3 AND launch_claimed=1 AND settled=0 AND checkpoint IS NULL",
                &[host.into(), pass.id.as_str().into(), pass.mission_id.as_str().into()])?;
            if count == 1 {
                release_unclaimed(db, host, &mut ledger)?;
                ledger.mission.revision += 1;
                ledger.save(db)?;
            }
            Ok(())
        })
    }

    /// Persist the initial session and consume the right to launch in one transaction.
    /// A duplicate controller gets false. A task ID collision cannot overwrite history.
    pub fn mission_claim_launch_with_task(
        &self,
        host: &str,
        id: &str,
        task: &vapor_proto::TaskRecord,
    ) -> Result<bool, String> {
        if task.id != id
            || task.host_id.as_ref().map(|h| h.0.as_str()) != Some(host)
            || task.state != vapor_proto::TaskState::Launching
        {
            return Err("Mission launch session identity mismatch".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission launch targets another host".into());
        }
        guard.conn.with_tx(|conn| {
            let Some(row) = run_row(conn, host, id)? else {
                return Err("Mission run not found on this host".into());
            };
            if row.get_i64(4) != 0 || row.get_i64(6) != 0 {
                return Ok(false);
            }
            let run = run_value(&row)?;
            let scope = &run.admission.brief;
            if task.project != scope.project || task.cwd != scope.cwd {
                return Err("Mission launch session outside admitted scope".into());
            }
            if !request_wait::may_launch(conn, host, &run)? {
                return Ok(false);
            }
            if !conn
                .query("SELECT 1 FROM core_tasks WHERE id=?1", &[id.into()])?
                .is_empty()
            {
                return Err("Mission launch session ID already exists".into());
            }
            let stamp = guard.stamp(task.updated_at_secs.saturating_mul(1000))?;
            super::write_task(
                conn,
                guard.fts5_enabled,
                stamp,
                task,
                0,
                guard.mission_shadow_host.as_deref(),
            )?;
            super::session_views::birth(conn, task, host)?;
            conn.execute_cached(
                "INSERT INTO _vapor_fuel_births(task,incarnation) SELECT task,incarnation
                 FROM _vapor_view_sources WHERE task=?1 AND live=1",
                &[id.into()],
            )?;
            conn.execute(
                "UPDATE mission_runs SET launch_claimed=1,retry_at=0,retry_count=0 WHERE id=?1",
                &[id.into()],
            )?;
            Ok(true)
        })
    }

    /// Once true, absence of a process is an uncertain launch until the supervisor reconciles it.
    pub fn mission_claim_launch(&self, host: &str, id: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Ok(false);
        }
        guard.conn.with_tx(|db| {
            let Some(row) = run_row(db, host, id)? else {
                return Ok(false);
            };
            if row.get_i64(4) != 0
                || row.get_i64(6) != 0
                || !request_wait::may_launch(db, host, &run_value(&row)?)?
            {
                return Ok(false);
            }
            db.execute(
                "UPDATE mission_runs SET launch_claimed=1,retry_at=0,retry_count=0 WHERE id=?1",
                &[id.into()],
            )?;
            Ok(true)
        })
    }
}
fn page_limit(limit: usize) -> Result<SqlVal, String> {
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err("invalid Mission page size".into());
    }
    Ok((limit as i64).into())
}

const RUN_COLS: &str = "id,mission_id,reserve,started,launch_claimed,checkpoint,settled,actual,brief_generation,admission,retry_count,retry_at,price_basis,
    EXISTS(SELECT 1 FROM mission_fuel_stops WHERE run_id=mission_runs.id)";
fn run_identity(row: &SqlRow) -> MissionRun {
    MissionRun {
        id: row.get_string(0),
        mission_id: row.get_string(1),
        reserved_microfuel: row.get_i64(2),
        started_at_secs: row.get_u64(3),
    }
}

fn run_value(row: &SqlRow) -> Result<StoredMissionRun, String> {
    let actual = row.0.get(7).and_then(SqlVal::as_i64);
    Ok(StoredMissionRun {
        run: run_identity(row),
        admission: decode(&row.get_string(9))?,
        retry_count: row.get_u64(10) as u32,
        retry_at_secs: row.get_u64(11),
        launch_claimed: row.get_i64(4) != 0,
        checkpoint: row.get_opt_string(5).map(|s| decode(&s)).transpose()?,
        estimated_settlement: row.get_i64(6) != 0 && actual.is_none(),
        actual_microfuel: actual,
        price_basis: row.get_opt_string(12),
        fuel_stop_pending: row.get_i64(13) != 0,
    })
}
fn run_row(db: &SqliteConn, host: &str, id: &str) -> Result<Option<SqlRow>, String> {
    Ok(db
        .query(
            &format!("SELECT {RUN_COLS} FROM mission_runs WHERE host=?1 AND id=?2"),
            &[host.into(), id.into()],
        )?
        .pop())
}
impl VaporStore {
    /// Limit the live meter to claimed passes. Historical estimates are
    /// retried separately and cannot authorize a stop.
    pub fn mission_live_passes(&self, host: &str) -> Result<Vec<(MissionRun, bool)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission meter targets another host".into());
        }
        let rows = guard.conn.query(
            "SELECT id,mission_id,reserve,started,
                    EXISTS(SELECT 1 FROM mission_fuel_stops WHERE run_id=mission_runs.id)
             FROM mission_runs
             WHERE host=?1 AND actual IS NULL AND settled=0 AND launch_claimed=1",
            &[host.into()],
        )?;
        Ok(rows
            .iter()
            .map(|row| (run_identity(row), row.get_i64(4) != 0))
            .collect())
    }

    /// Record the first crossing without settling the pass. A grant, refill
    /// or prior settlement during pricing must be visible to this decision.
    pub fn mission_request_fuel_stop(
        &self,
        host: &str,
        id: &str,
        charge: &MeasuredFuel,
        now: u64,
    ) -> Result<bool, String> {
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission meter targets another host".into());
        }
        guard.conn.with_tx(|db| {
            let mut rows = db.query(
                "SELECT m.data, r.reserve,
                        EXISTS(SELECT 1 FROM mission_fuel_stops WHERE run_id=r.id)
                 FROM mission_runs r
                 JOIN mission_records m ON r.mission_id=m.id AND r.host=m.host
                 WHERE r.host=?1 AND r.id=?2 AND r.launch_claimed=1
                   AND r.settled=0 AND r.actual IS NULL",
                &[host.into(), id.into()],
            )?;
            let Some(row) = rows.pop() else {
                return Ok(false);
            };
            let mut ledger: Ledger = decode(&row.get_string(0))?;
            if ledger.mission.active_run_id.as_deref() != Some(id) {
                return Ok(false);
            }
            if row.get_i64(2) != 0 {
                return Ok(true);
            }
            ledger.accrue(now);
            ledger.charge(row.get_i64(1), Some(charge.microfuel))?;
            if ledger.mission.balance_microfuel >= 0 {
                return Ok(false);
            }
            db.execute(
                "INSERT INTO mission_fuel_stops(run_id, observed) VALUES(?1,?2)",
                &[id.into(), charge.microfuel.into()],
            )?;
            Ok(true)
        })
    }

    pub fn mission_run(&self, host: &str, id: &str) -> Result<Option<StoredMissionRun>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        run_row(&guard.conn, host, id)?
            .as_ref()
            .map(run_value)
            .transpose()
    }
    /// Newest first. An opaque run ID resumes the same host and Mission in strict order.
    /// `started` is in whole seconds and run ids are random, so passes that start in the
    /// same second are ordered by insertion (`rowid`), never by id.
    pub fn mission_passes(
        &self,
        host: &str,
        mission_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredMissionRun>, String> {
        let limit = page_limit(limit)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = if let Some(id) = after {
            let cursor = guard.conn.query(
                "SELECT started,rowid FROM mission_runs WHERE id=?1 AND mission_id=?2 AND host=?3",
                &[id.into(), mission_id.into(), host.into()],
            )?;
            let cursor = cursor.first().ok_or("invalid Mission run cursor")?;
            let sql = format!(
                "SELECT {RUN_COLS} FROM mission_runs WHERE host=?1 AND mission_id=?2
                AND (started,rowid)<(?3,?4) ORDER BY started DESC,rowid DESC LIMIT ?5"
            );
            guard.conn.query(
                &sql,
                &[
                    host.into(),
                    mission_id.into(),
                    cursor.get_i64(0).into(),
                    cursor.get_i64(1).into(),
                    limit,
                ],
            )?
        } else {
            let sql = format!(
                "SELECT {RUN_COLS} FROM mission_runs WHERE host=?1 AND mission_id=?2
                ORDER BY started DESC,rowid DESC LIMIT ?3"
            );
            guard
                .conn
                .query(&sql, &[host.into(), mission_id.into(), limit])?
        };
        rows.iter().map(run_value).collect()
    }

    pub fn mission_due_recoveries(
        &self,
        host: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<StoredMissionRun>, String> {
        validate_time(now)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        page_limit(limit)?;
        let sql = format!(
            "SELECT {RUN_COLS} FROM mission_runs WHERE host=?1 AND settled=?2
            AND actual IS NULL AND retry_at<=?3 ORDER BY retry_at,id LIMIT ?4"
        );
        let due = |settled: i64, count: usize| {
            guard.conn.query(
                &sql,
                &[
                    host.into(),
                    settled.into(),
                    now.into(),
                    (count as i64).into(),
                ],
            )
        };
        let mut rows = due(0, limit)?;
        // A backlog of slow pricing jobs cannot hide live sessions. Keep one
        // quarter of each reconciliation batch available for late receipts.
        let price_slots = if limit == 1 && !rows.is_empty() {
            0
        } else {
            (limit / 4).max(1)
        };
        let prices = due(1, price_slots)?;
        rows.truncate(limit - prices.len());
        rows.extend(prices);
        rows.iter().map(run_value).collect()
    }
    pub fn mission_next_recovery(&self, host: &str) -> Result<Option<u64>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sql = "SELECT retry_at FROM mission_runs WHERE host=?1 AND actual IS NULL ORDER BY retry_at,id LIMIT 1";
        Ok(guard
            .conn
            .query(sql, &[host.into()])?
            .first()
            .map(|r| r.get_u64(0)))
    }
    /// A checkpoint, settlement or concurrent controller can advance a run while a receipt is read.
    /// A stale observation must leave the new phase immediately eligible.
    pub fn mission_defer_recovery(
        &self,
        host: &str,
        observed: &StoredMissionRun,
        until: u64,
    ) -> Result<(), String> {
        validate_time(until)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission recovery targets another host".into());
        }
        let sql="UPDATE mission_runs SET retry_at=?3,retry_count=CASE WHEN ?3=0 THEN 0 ELSE min(retry_count+1,4294967295) END
            WHERE host=?1 AND id=?2 AND actual IS NULL AND retry_count=?4 AND launch_claimed=?5
            AND (checkpoint IS NOT NULL)=?6 AND settled=?7";
        guard.conn.execute(
            sql,
            &[
                host.into(),
                observed.run.id.as_str().into(),
                until.into(),
                i64::from(observed.retry_count).into(),
                observed.launch_claimed.into(),
                observed.checkpoint.is_some().into(),
                observed.estimated_settlement.into(),
            ],
        )?;
        Ok(())
    }
    pub fn mission_retry_run(&self, host: &str, id: &str) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission recovery targets another host".into());
        }
        let sql = "UPDATE mission_runs SET retry_at=0,retry_count=0 WHERE host=?1 AND id=?2 AND actual IS NULL";
        guard.conn.execute(sql, &[host.into(), id.into()])?;
        Ok(())
    }
    pub fn mission_retry_launches(&self, host: &str) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission recovery targets another host".into());
        }
        let sql = "UPDATE mission_runs SET retry_at=0,retry_count=0 WHERE host=?1 AND launch_claimed=0 AND actual IS NULL AND retry_at!=0";
        guard.conn.execute(sql, &[host.into()])?;
        Ok(())
    }
    pub fn mission_runs(
        &self,
        host: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredMissionRun>, String> {
        self.list_mission_runs(host, after, limit, false)
    }
    pub fn mission_recovery_runs(
        &self,
        host: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredMissionRun>, String> {
        self.list_mission_runs(host, after, limit, true)
    }
    fn list_mission_runs(
        &self,
        host: &str,
        after: Option<&str>,
        limit: usize,
        unresolved: bool,
    ) -> Result<Vec<StoredMissionRun>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let filter = if unresolved { "AND actual IS NULL" } else { "" };
        let sql = format!(
            "SELECT {RUN_COLS} FROM mission_runs WHERE host=?1 AND id>?2 {filter} ORDER BY id LIMIT ?3"
        );
        let rows = guard.conn.query(
            &sql,
            &[host.into(), after.unwrap_or("").into(), page_limit(limit)?],
        )?;
        rows.iter().map(run_value).collect()
    }

    pub fn mission_checkpoint(
        &self,
        host: &str,
        checkpoint: &MissionCheckpoint,
        now: u64,
    ) -> Result<Mission, String> {
        self.mission_checkpoint_from_pass(host, checkpoint, false, now)
    }

    // Route evidence comes from the host. The writer cannot select a provider
    // in its checkpoint. Retries compare only the permanent checkpoint fields.
    pub fn mission_checkpoint_from_pass(
        &self,
        host: &str,
        checkpoint: &MissionCheckpoint,
        claude_only: bool,
        now: u64,
    ) -> Result<Mission, String> {
        if checkpoint.result.trim().is_empty()
            || checkpoint.result.len() > 65536
            || checkpoint.goals.len() > 128
            || checkpoint
                .goals
                .iter()
                .any(|g| g.title.trim().is_empty() || g.title.len() > 1024)
        {
            return Err("invalid Mission checkpoint".into());
        }
        match &checkpoint.next_wake {
            MissionWake::Event { key } if key.starts_with(request_wait::PREFIX) => {
                request_wait::parts(key)?;
            }
            wake => validate_wake(wake)?,
        }
        self.store_checkpoint(host, &checkpoint.run_id, Some(checkpoint), claude_only, now)
    }

    /// Called only after observing the wrapper's exit. The live meter may have
    /// recorded a stop since the supervisor read this run. Resolve the cause
    /// and preserve any racing agent checkpoint in the same transaction.
    pub fn mission_checkpoint_on_exit(
        &self,
        host: &str,
        id: &str,
        now: u64,
    ) -> Result<Mission, String> {
        self.store_checkpoint(host, id, None, false, now)
    }

    fn store_checkpoint(
        &self,
        host: &str,
        id: &str,
        submitted: Option<&MissionCheckpoint>,
        claude_only: bool,
        now: u64,
    ) -> Result<Mission, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission run belongs to another host".into());
        }
        guard.conn.with_tx(|db| {
            let row = run_row(db, host, id)?
                .ok_or("Mission run not found on this host")?;
            let run = run_value(&row)?;
            let mut s = require(db, host, &run.run.mission_id, now)?;
            let mut original = submitted.cloned().unwrap_or_else(|| MissionCheckpoint {
                run_id: id.into(),
                result: if run.fuel_stop_pending {
                    "Vapor requested a stop when this pass exceeded the Mission’s fuel budget. The session exited before recording its checkpoint. Check the work and fuel before waking this Mission."
                } else {
                    "The session exited before recording its checkpoint. Review the session before waking this Mission."
                }.into(),
                summary: None,
                goals: run.admission.goals.clone(),
                next_work_class: None,
                next_wake: MissionWake::Manual,
            });
            let summary = original.summary.take();
            let checkpoint = &original;
            if let Some(prior) = run.checkpoint {
                if prior != *checkpoint {
                    return Err("Mission checkpoint conflict".into());
                }
                return Ok(s.mission);
            }
            if !run.launch_claimed || s.mission.active_run_id.as_deref() != Some(&checkpoint.run_id)
            {
                return Err("inactive Mission run".into());
            }
            if let MissionWake::Question { question_id } = &checkpoint.next_wake
                && db
                    .query(
                        "SELECT 1 FROM plugin_forum__questions WHERE id=?1 AND project=?2",
                        &[
                            question_id.as_str().into(),
                            run.admission.brief.project.as_str().into(),
                        ],
                    )?
                    .is_empty()
            {
                return Err("Forum question not found in this Mission's project".into());
            }
            if let MissionWake::Event { key } = &checkpoint.next_wake
                && key.starts_with(request_wait::PREFIX)
            {
                if s.brief_generation != row.get_u64(8) || s.mission.status != MissionStatus::Active
                {
                    return Err("the Mission changed before its request was parked".into());
                }
                request_wait::bind(db, &s, &checkpoint.run_id, key)?;
            }
            db.execute(
                "UPDATE mission_runs SET checkpoint=?2,retry_at=0,retry_count=0 WHERE id=?1",
                &[
                    checkpoint.run_id.as_str().into(),
                    encode(checkpoint)?.into(),
                ],
            )?;
            s.mission.goals = checkpoint.goals.clone();
            s.mission.last_result = Some(checkpoint.result.clone());
            db.execute_cached(
                "DELETE FROM _vapor_mission_summaries WHERE mission=?1 AND host=?2",
                &[s.mission.id.as_str().into(), host.into()],
            )?;
            // An optional malformed preview cannot cost a pass its original result.
            if let Some(text) = summary
                .as_deref()
                .and_then(|s| usable_summary(s, &checkpoint.result))
                && !run.waits_for_mailbox()
                && !checkpoint.next_wake.is_mailbox()
                && crate::mission_effects::automatic::mission_permitted(
                    db,
                    host,
                    run.run.started_at_secs,
                    claude_only,
                    now,
                )
            {
                db.execute_cached(
                    "INSERT INTO _vapor_mission_summaries(mission,host,summary) VALUES(?1,?2,?3)",
                    &[s.mission.id.as_str().into(), host.into(), text.into()],
                )?;
            }
            // A checkpoint from an older brief cannot replace an owner's newer wake policy.
            if s.brief_generation == row.get_u64(8) {
                s.mission.next_work_class = checkpoint.next_work_class.or_else(|| {
                    checkpoint
                        .goals
                        .iter()
                        .find(|goal| !goal.done)
                        .and_then(|goal| goal.work_class)
                });
                s.mission.brief.wake = checkpoint.next_wake.clone();
                // Keep the existing interval's phase when an agent returns its starting schedule.
                if let MissionWake::Interval {
                    every_secs,
                    next_at_secs,
                } = s.mission.brief.wake
                    && next_at_secs <= run.run.started_at_secs
                {
                    s.mission.brief.wake =
                        interval_after(next_at_secs, every_secs, run.run.started_at_secs);
                }
            }
            s.mission.revision += 1;
            s.save(db)?;
            Ok(s.mission)
        })
    }
    /// An incomplete pass retains the larger of its reservation or its observed
    /// crossing. A complete receipt replaces that hold at the original exit time.
    pub fn mission_settle(
        &self,
        host: &str,
        id: &str,
        actual_microfuel: Option<i64>,
        now: u64,
    ) -> Result<Mission, String> {
        let receipt = actual_microfuel
            .map(|value| MeasuredFuel::new(value, None))
            .transpose()?;
        self.mission_settle_receipt(host, id, receipt, now)
    }

    /// Keep the catalog supplied by the receipt that first settled the measured charge.
    pub fn mission_settle_receipt(
        &self,
        host: &str,
        id: &str,
        receipt: Option<MeasuredFuel>,
        now: u64,
    ) -> Result<Mission, String> {
        let actual_microfuel = receipt.as_ref().map(|r| r.microfuel);
        let price_basis = receipt.and_then(|r| r.price_basis);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != super::normalize_device_hex16(host) {
            return Err("Mission run belongs to another host".into());
        }
        guard.conn.with_tx(|db| {
            let row = run_row(db, host, id)?.ok_or("Mission run not found on this host")?;
            let run = run_value(&row)?;
            let mut s = require(db, host, &run.run.mission_id, now)?;
            if let Some(measured) = run.actual_microfuel {
                if actual_microfuel.is_some_and(|v| v != measured)
                    || run.price_basis.as_ref().zip(price_basis.as_ref()).is_some_and(|(stored, incoming)| stored != incoming) {
                    return Err("Mission settlement conflict".into());
                }
                return Ok(s.mission);
            }
            if run.estimated_settlement && actual_microfuel.is_none() {
                return Ok(s.mission);
            }
            if run.checkpoint.is_none() {
                return Err("Mission checkpoint required".into());
            }
            if !run.estimated_settlement {
                if s.mission.active_run_id.as_deref() != Some(id) {
                    return Err("inactive Mission run".into());
                }
                s.mission.active_run_id = None;
            }
            if !run.estimated_settlement {
                if actual_microfuel.is_none(){ settlement::start(db,&s)?; }
                settlement::record(db,&s.mission.id,s.accrued_at,&settlement::Entry::Finish(run.run.reserved_microfuel),Some(id))?;
                let hold = if actual_microfuel.is_none() {
                    settlement::stop_hold(db, id, run.run.reserved_microfuel)?
                } else { None };
                s.charge(run.run.reserved_microfuel,actual_microfuel.or(hold))?;
            }
            db.execute("UPDATE mission_capacity_holds SET finished_at=coalesce(finished_at,?2) WHERE run_id=?1", &[id.into(),now.into()])?;
            db.execute(
                "UPDATE mission_runs SET actual=?2,price_basis=?3,settled=1,retry_at=0,retry_count=0 WHERE id=?1",
                &[id.into(), actual_microfuel.map_or(SqlVal::Null, Into::into), price_basis.into()],
            )?;
            if actual_microfuel.is_some() {
                db.execute("DELETE FROM mission_fuel_stops WHERE run_id=?1", &[id.into()])?;
            }
            if run.estimated_settlement && !settlement::replay(db,&mut s,id)? {
                // Only development snapshots from before financial journaling
                // can have an estimate without its history. A missing historical
                // cap/grant timeline cannot substantiate extra savings.
                let delta=run.run.reserved_microfuel-actual_microfuel.unwrap_or(run.run.reserved_microfuel);
                if delta<0 {
                    settlement::record(db,&s.mission.id,s.accrued_at,&settlement::Entry::Grant(delta),None)?;
                    s.mission.balance_microfuel=s.mission.balance_microfuel.checked_add(delta).ok_or("Mission balance overflow")?;
                    if let Some((balance,_))=&mut s.refundable_balance{
                        *balance=balance.checked_add(delta).ok_or("Mission balance overflow")?;
                    }
                }
            }
            s.mission.revision += 1;
            s.save(db)?;
            Ok(s.mission)
        })
    }
}

#[cfg(test)]
mod tests;
