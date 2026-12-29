// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Imports each mission once and checks for changes after a rollback.
//!
//! Keep the old tables for rollback, with the missions we took over paused there.
//! This file goes together with those tables.

use super::*;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use vapor_os::private_file;
use vapor_proto::home::Family;

const DAY: u64 = 86_400;
const IMPORT_WARNING: &str = "missions/import";
/// The manager may rest this long. It takes a later check for the mistake of a wrong clock.
const LATEST: u64 = 7 * DAY;
const LEGACY_IMPORT_NOTE: &str = "Entries above were written for the old version.";
const NO_DATE: &str = "It had no next date, so it is paused until you resume it.";
const FORUM: &str = "Its brief names Vapor Forum. Choose a place for reports in the mission chat. \
                     It is paused until you resume it.";
const DISPUTED: &str = "Your devices have different answers to its question. Answer it again. \
                        It is paused until you resume it.";
const SPARE: &str = "Vapor does not check for spare capacity, keep your fuel reserve, or \
                     wait for a reset within your time limit.";

#[derive(Deserialize)]
struct Ledger {
    mission: Old,
}

#[derive(Deserialize)]
struct Old {
    id: String,
    status: Was,
    brief: Brief,
    goals: Vec<Goal>,
    /// The pass that works, or whose usage wasn't counted so far.
    active_run_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Was {
    Active,
    Paused,
    Ended,
}

#[derive(Deserialize)]
struct Brief {
    title: String,
    project: String,
    cwd: String,
    instructions: String,
    wake: Wake,
    spare_capacity: Option<Value>,
}

#[derive(Deserialize)]
struct Goal {
    title: String,
    done: bool,
}

/// What an old Mission waited for.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Wake {
    At {
        at_secs: Secs,
    },
    Interval {
        every_secs: u64,
        next_at_secs: Secs,
    },
    /// A question in Forum.
    Question {
        question_id: String,
    },
    /// With this prefix, a question in Needs you. Any other event came from a command that
    /// is gone.
    Event {
        key: String,
    },
    #[serde(other)]
    Manual,
}

const NEEDS_YOU: &str = "vapor.request.v1/";

struct Asked {
    id: String,
    question: String,
    /// Who ended it, and how.
    answer: Option<(Author, EntryKind, String)>,
    /// It has answers, and the person's devices don't agree on one. So none of them counts.
    disputed: bool,
    at: Secs,
}

fn has_table(conn: &SqliteConn, name: &str) -> Result<bool, String> {
    let sql = "SELECT 1 FROM sqlite_schema WHERE name=?1";
    Ok(!conn.query_cached(sql, &[name.into()])?.is_empty())
}

/// Whether this is a Mission from before 0.8 that couldn't be moved. The next start tries again.
pub(super) fn left_behind(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    let old = "SELECT 1 FROM mission_records WHERE id=?1";
    Ok(has_table(conn, "mission_records")? && !conn.query_cached(old, &[id.into()])?.is_empty())
}

fn prepare_imports(conn: &SqliteConn, now: Secs) -> Result<(), String> {
    let columns = conn.query("PRAGMA table_info(_vapor_mission_imports)", &[])?;
    if columns.is_empty() {
        conn.exec_batch("CREATE TABLE _vapor_mission_imports(
            id TEXT PRIMARY KEY, version TEXT NOT NULL, brief TEXT NOT NULL, imported INTEGER NOT NULL)")?;
    } else if !columns.iter().any(|c| c.text(1) == "imported") {
        // Earlier builds recorded the time only in the log. If the note is missing,
        // avoid presenting a past approval as a new instruction.
        conn.exec_batch("ALTER TABLE _vapor_mission_imports ADD COLUMN imported INTEGER")?;
        conn.execute(
            "UPDATE _vapor_mission_imports SET imported=coalesce((
                SELECT at FROM mission_log WHERE mission_id=_vapor_mission_imports.id
                AND author='vapor' AND kind='note' AND text=?1 ORDER BY seq LIMIT 1),?2)",
            &[LEGACY_IMPORT_NOTE.into(), now.into()],
        )?;
    }
    Ok(())
}

impl VaporStore {
    /// The import rolled back. Report the wait in a separate transaction.
    pub fn mission_import_warning(&self, host: &str, now: Secs) -> Result<(), String> {
        self.write_missions(|conn| {
            review(
                conn,
                host,
                IMPORT_WARNING,
                "Mission managers and new workers are waiting".into(),
                "Vapor couldn't import saved missions. Nothing is lost. \
                 Open sessions stay open. Vapor will keep trying once a minute."
                    .into(),
                now,
            )
        })
    }

    /// Brings over every old Mission and every open question to the person that isn't here yet.
    /// `folder` gets what a mission wrote in Forum. Each start also pauses old schedules
    /// resumed since the last update. An unreadable Mission stays behind with a warning.
    pub fn move_old_missions(
        &self,
        host: &str,
        folder: Option<&Path>,
        now: Secs,
    ) -> Result<Vec<String>, String> {
        let has_old = self.read_missions(|conn| has_table(conn, "mission_records"))?;
        // Clear a warning from this daemon or an earlier one only on commit.
        let clear =
            |conn: &SqliteConn| notifications::clear_in(conn, &by_vapor(host, now), IMPORT_WARNING);
        // Files take a while, and nobody else can write to the database during a transaction.
        let reports = match folder.filter(|_| has_old) {
            Some(folder) => self.read_missions(|conn| reports(conn, host, folder))?,
            None => Reports::default(),
        };
        self.write_missions(|conn| {
            prepare_imports(conn, now)?;
            if !has_old {
                move_answers(conn)?;
                clear(conn)?;
                return Ok(Vec::new());
            }
            move_forum_answers(conn, host, now)?;
            if folder.is_some() {
                // Only profiles that imported Forum need to find failed writes at startup.
                conn.exec_batch(&format!(
                    "CREATE INDEX IF NOT EXISTS _vapor_failed_reports
                     ON mission_log(mission_id,seq) WHERE {FAILED_REPORT}"
                ))?;
            }
            for (id, note) in &reports.recovered {
                append(conn, id, note, now)?;
            }
            let (mut waiting, mut unread) = (Vec::new(), Vec::new());
            for row in conn.query(
                "SELECT o.id,o.data,m.status,m.title,i.version,i.brief
                 FROM mission_records o LEFT JOIN missions m ON m.id=o.id
                 LEFT JOIN _vapor_mission_imports i ON i.id=o.id
                 WHERE o.host=?1 ORDER BY o.id",
                &[host.into()],
            )? {
                let id = row.text(0);
                let (mut version, mut brief) = fingerprint(row.text(1));
                let files = reports.new.get(id).map_or(&[][..], Vec::as_slice);
                if row.text(2).is_empty() {
                    let old = match row.json::<Ledger>(1) {
                        Ok(old) if old.mission.id == id => old,
                        Ok(_) => {
                            unread.push(format!("The Mission {id} has a different ID in its record."));
                            continue;
                        }
                        Err(e) => {
                            unread.push(format!("The Mission {id} can't be read: {e}"));
                            continue;
                        }
                    };
                    waiting.extend(move_one(conn, host, &old.mission, files, now)?);
                } else {
                    if row.text(4) == version && row.text(5) == brief {
                        continue;
                    }
                    // Earlier builds counted the wake. If only the digest format
                    // changed, replace it below without pausing the mission.
                    let edited = row.text(5) != brief
                        && row.text(5) != brief_digest(&row.json::<Value>(1).unwrap_or_default());
                    if row.text(4) != version || edited {
                        move_later_results(conn, id, files, now)?;
                        reconcile(conn, host, &row, edited, now)?;
                    }
                }
                // Remember the record after our own pause and any refund. Neither is an edit
                // by the person on the next start.
                if let Some(paused) = pause_old(conn, host, id)? {
                    (version, brief) = fingerprint(&paused);
                }
                conn.execute_cached(
                    "INSERT INTO _vapor_mission_imports(id,version,brief,imported) VALUES(?1,?2,?3,?4)
                     ON CONFLICT(id) DO UPDATE SET version=excluded.version,brief=excluded.brief",
                    &[id.into(), version.into(), brief.into(), now.into()],
                )?;
            }
            move_answers(conn)?;
            move_questions(conn, host)?;
            if !waiting.is_empty() {
                list_waiting(conn, host, &waiting, now)?;
            }
            clear(conn)?;
            Ok(unread)
        })
    }
}

/// An edit advances the revision even if the status ends up paused again. Save a digest
/// of the brief separately so we can say when it changed without keeping another copy.
fn fingerprint(data: &str) -> (String, String) {
    let mut ledger = serde_json::from_str::<Value>(data).unwrap_or_default();
    let mission = &ledger["mission"];
    let version = match mission["revision"].as_u64() {
        Some(revision) => format!("{revision}/{}", mission["status"]),
        None => format!("{:x}", Sha256::digest(data)),
    };
    // A 0.7 checkpoint copies its next wake into the brief.
    if let Some(brief) = ledger
        .pointer_mut("/mission/brief")
        .and_then(Value::as_object_mut)
    {
        brief.remove("wake");
    }
    (version, brief_digest(&ledger))
}

fn brief_digest(ledger: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(ledger["mission"]["brief"].to_string())
    )
}

/// The two versions can have different briefs. Keep this one, and never restart work
/// because the person changed the other one.
fn reconcile(
    conn: &SqliteConn,
    host: &str,
    row: &SqlRow,
    edited: bool,
    now: Secs,
) -> Result<(), String> {
    let id = row.text(0);
    let key = format!("missions/changed/{id}");
    let data = row.json::<Value>(1).unwrap_or_default();
    let old = &data["mission"];
    if row.text(2) == "archived" {
        return Ok(());
    }
    // Reconciliation either archives the mission or leaves it paused.
    notice::withdraw(conn, host, id, now)?;
    if old["status"] == "ended" {
        withdraw_all(conn, host, id, now)?;
        notifications::clear_in(conn, &by_vapor(host, now), &key)?;
        conn.execute_cached(
            "UPDATE missions SET status='archived',check_at=NULL,updated=?2 WHERE id=?1",
            &[id.into(), now.into()],
        )?;
        return note(
            conn,
            id,
            "Vapor archived the imported mission because it ended.",
            now,
        );
    }
    let change = if old["status"].is_null() {
        "Vapor couldn't read the imported mission record."
    } else if row.text(4).is_empty() {
        "Vapor can't tell whether this mission changed since its first import."
    } else if edited {
        "The imported mission brief changed. Vapor kept the brief you have here."
    } else if old["status"] == "active" {
        "The imported mission resumed."
    } else {
        "The imported mission changed and is paused."
    };
    let mut reason = change.to_owned();
    if !old["brief"]["spare_capacity"].is_null() {
        reason.push(' ');
        reason.push_str(SPARE);
    }
    if row.text(2) == "active" {
        let line = format!("{reason} It is paused until you resume it.");
        conn.execute_cached(
            "UPDATE missions SET status='paused',check_at=NULL,status_line=?2 WHERE id=?1",
            &[id.into(), line.into()],
        )?;
        append(
            conn,
            id,
            &NewEntry {
                author: Author::Vapor,
                kind: EntryKind::Note,
                text: reason.clone(),
                session: None,
                key: None,
            },
            now,
        )?;
    }
    let title = one_line(row.text(3));
    let body =
        format!("{title}\n\n{reason}\n\nReview the brief and schedule before you resume it.");
    review(
        conn,
        host,
        &key,
        "A mission needs your review".into(),
        body,
        now,
    )
}

/// A rollback may have resumed an old mission since the first move. On every
/// start clear both the dates 0.7 reads and the status it uses to rebuild them.
fn pause_old(conn: &SqliteConn, host: &str, id: &str) -> Result<Option<String>, String> {
    let paused = conn.query_cached(
        "UPDATE mission_records SET data=json_set(data,'$.mission.status','paused'),
             due=NULL,affordable_at=NULL,waiting_question=NULL
         WHERE host=?1 AND id=?2 AND CASE WHEN json_valid(data) THEN json_extract(data,'$.mission.status') END='active'
         RETURNING json_extract(data,'$.mission.active_run_id')",
        &[host.into(),id.into()],
    )?;
    let Some(row) = paused.first() else {
        return Ok(None);
    };
    if let Some(run) = row.get_opt_string(0) {
        release_unclaimed(conn, host, id, &run)?;
    }
    Ok(conn
        .query_cached("SELECT data FROM mission_records WHERE id=?1", &[id.into()])?
        .first()
        .map(|row| row.get_string(0)))
}

/// 0.7 also launches reserved passes from its recovery queue, without checking
/// the mission's status. Follow its pause rule for a pass no wrapper claimed.
fn release_unclaimed(conn: &SqliteConn, host: &str, id: &str, run: &str) -> Result<(), String> {
    let Some(pass) = conn
        .query(
            "UPDATE mission_runs SET actual=0,settled=1,retry_at=0,retry_count=0
         WHERE host=?1 AND mission_id=?2 AND id=?3 AND launch_claimed=0 AND settled=0
         RETURNING reserve,brief_generation,admission",
            &[host.into(), id.into(), run.into()],
        )?
        .pop()
    else {
        return Ok(());
    };
    let row = conn
        .query("SELECT data FROM mission_records WHERE id=?1", &[id.into()])?
        .pop()
        .ok_or("The old mission is missing.")?;
    let mut ledger: Value = row.json(0).map_err(|e| e.to_string())?;
    let reserve = pass.get_i64(0);
    let refund = ledger["refundable_balance"].take();
    if let (Some(balance), Some(remainder)) = (refund[0].as_i64(), refund[1].as_i64()) {
        ledger["mission"]["balance_microfuel"] = balance.into();
        ledger["remainder"] = remainder.into();
    } else {
        // Older reservations predate the saved balance.
        let balance = ledger["mission"]["balance_microfuel"]
            .as_i64()
            .ok_or("The old mission has no balance.")?;
        ledger["mission"]["balance_microfuel"] = balance
            .checked_add(reserve)
            .ok_or("Mission balance overflow")?
            .into();
    }
    ledger["mission"]["active_run_id"] = Value::Null;
    ledger["mission"]["pending_wake"] = true.into();
    if ledger["brief_generation"] == pass.get_u64(1)
        && let Ok(admission) = pass.json::<Value>(2)
        && let Some(wake) = admission["brief"].get("wake")
    {
        if let Some(question) = wake["question_id"].as_str() {
            conn.execute(
                "DELETE FROM mission_question_receipts WHERE mission_id=?1 AND question=?2",
                &[id.into(), question.into()],
            )?;
        }
        ledger["mission"]["brief"]["wake"] = wake.clone();
        ledger["mission"]["next_work_class"] = admission["next_work_class"].clone();
        if ledger["mission"]["pending_event"].is_null() {
            ledger["mission"]["pending_event"] = admission["pending_event"].clone();
        }
    }
    // The old version can replay the balance when a final price arrives later.
    if has_table(conn, "mission_fuel_anchors")? {
        conn.execute(
            "INSERT INTO mission_fuel_entries(mission,at_secs,event,run_id)
             SELECT mission,?2,json_object('Finish',?3),?4 FROM mission_fuel_anchors WHERE mission=?1",
            &[id.into(), ledger["accrued_at"].as_u64().unwrap_or_default().into(), reserve.into(), run.into()],
        )?;
    }
    if has_table(conn, "mission_capacity_holds")? {
        conn.execute(
            "DELETE FROM mission_capacity_holds WHERE run_id=?1",
            &[run.into()],
        )?;
    }
    conn.execute(
        "UPDATE mission_records SET data=?2 WHERE id=?1",
        &[id.into(), ledger.to_string().into()],
    )?;
    Ok(())
}

/// 0.7.85 advances the revision when a pass saves its result. Import only
/// new results, without moving the manager's read position past them.
fn move_later_results(
    conn: &SqliteConn,
    id: &str,
    files: &[NewEntry],
    now: Secs,
) -> Result<(), String> {
    for file in files {
        append(conn, id, file, now)?;
    }
    for run in conn.query_cached(
        "SELECT id,started,json_extract(checkpoint,'$.result') FROM mission_runs
         WHERE mission_id=?1 AND json_valid(checkpoint) AND id NOT IN (
             SELECT session_id FROM mission_log WHERE mission_id=?1
             AND kind IN ('result','problem') AND session_id IS NOT NULL)
         ORDER BY started,rowid",
        &[id.into()],
    )? {
        // If every report is already pending, only the result is new.
        // Keep it out of the previous import's title-only report batch.
        let key = files
            .is_empty()
            .then(|| format!("import-result/{}", run.text(0)));
        move_result(conn, id, &run, key)?;
    }
    Ok(())
}

fn move_result(
    conn: &SqliteConn,
    id: &str,
    run: &SqlRow,
    key: Option<String>,
) -> Result<(), String> {
    let Some(mut text) = run.get_opt_string(2) else {
        return Ok(());
    };
    if text.trim().is_empty() {
        return Ok(());
    }
    // Vapor wrote this one itself, when a session ended without a result.
    let lost = text.contains("session exited before recording its checkpoint");
    let (author, kind) = if lost {
        (Author::Vapor, EntryKind::Problem)
    } else {
        (Author::Worker, EntryKind::Result)
    };
    text.truncate(text.floor_char_boundary(MAX_TEXT));
    let result = NewEntry {
        author,
        kind,
        text,
        session: Some(run.get_string(0)),
        key,
    };
    append(conn, id, &result, run.get_u64(1)).map(drop)
}

/// Returns the name of a Mission that was active and comes over paused.
fn move_one(
    conn: &SqliteConn,
    host: &str,
    old: &Old,
    files: &[NewEntry],
    now: Secs,
) -> Result<Option<String>, String> {
    let (id, brief) = (old.id.as_str(), &old.brief);
    let runs = conn.query(
        "SELECT id,started,json_extract(checkpoint,'$.result') FROM mission_runs
         WHERE mission_id=?1 ORDER BY started,rowid",
        &[id.into()],
    )?;
    let without_result = |id: &&str| {
        let run = runs.iter().find(|run| run.text(0) == *id);
        run.is_none_or(|run| run.get_opt_string(2).is_none())
    };
    let working = old.active_run_id.as_deref().filter(without_result);
    let working = working.filter(|_| old.status != Was::Ended);

    let asked = waits_for(conn, brief)?;
    let disputed = asked.as_ref().filter(|asked| asked.disputed);
    let (every, run_at) = match brief.wake {
        Wake::Interval {
            every_secs,
            next_at_secs,
        } => (Some(every_secs.clamp(60, 366 * DAY)), Some(next_at_secs)),
        _ => (None, None),
    };
    let next = match (&brief.wake, &asked) {
        (Wake::At { at_secs }, _) => Some(*at_secs),
        (_, Some(asked)) if asked.answer.is_some() => Some(now),
        (_, Some(_)) => Some(now + DAY),
        _ => run_at.or(working.map(|_| now + DAY)),
    };
    let names_forum = ["Forum", "vapor forum"]
        .iter()
        .any(|name| brief.instructions.contains(name));
    let title = one_line(&brief.title);
    let spare;
    let (status, line, waiting) = match old.status {
        Was::Ended => (Status::Archived, "", None),
        _ if brief.spare_capacity.is_some() => {
            let body =
                format!("{title}\n\n{SPARE}\n\nResume it only if it can run without these limits.");
            review(
                conn,
                host,
                &format!("missions/changed/{id}"),
                "A mission lost its usage limits".into(),
                body,
                now,
            )?;
            spare = format!("{SPARE} It is paused until you resume it.");
            (Status::Paused, spare.as_str(), None)
        }
        Was::Paused => (Status::Paused, "", None),
        Was::Active if names_forum => (
            Status::Paused,
            FORUM,
            Some(format!("{title}: its brief names Vapor Forum")),
        ),
        Was::Active if disputed.is_some() => (
            Status::Paused,
            DISPUTED,
            Some(format!(
                "{title}: your devices have different answers to its question"
            )),
        ),
        Was::Active if next.is_none() => (Status::Paused, NO_DATE, Some(title.clone())),
        Was::Active => (Status::Active, "", None),
    };
    let check = next.filter(|_| status == Status::Active);
    let check = check.map(|at| at.min(now + LATEST));

    let created = runs.first().map_or(now, |run| run.get_u64(1));
    let latest = runs.last().map_or(now, |run| run.get_u64(1));
    conn.execute(
        "INSERT INTO missions(id,title,brief,folder,status,status_line,check_at,every_secs,run_at,
                              max_workers,manager,busy,created,updated)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13)",
        &[
            id.into(),
            title.into(),
            brief.instructions.as_str().into(),
            brief.cwd.as_str().into(),
            word(&status)?.into(),
            line.into(),
            or_null(check),
            or_null(every),
            or_null(run_at),
            u64::from(MAX_WORKERS).into(),
            manager(conn, old, working, check)?.into(),
            working.is_some().into(),
            created.into(),
        ],
    )?;

    let write = |author, kind, mut text: String, session, key, at| {
        text.truncate(text.floor_char_boundary(MAX_TEXT));
        let new = NewEntry {
            author,
            kind,
            text,
            session,
            key,
        };
        append(conn, id, &new, at)
    };
    let vapor = |text, at| write(Author::Vapor, EntryKind::Note, text, None, None, at);
    for file in files {
        append(conn, id, file, created)?;
    }
    let text = brief.instructions.clone();
    write(Author::Person, EntryKind::Brief, text, None, None, created)?;
    for run in &runs {
        move_result(conn, id, run, None)?;
    }
    if !old.goals.is_empty() {
        let mut text = String::from("Its goals:");
        for goal in &old.goals {
            let state = if goal.done { "done" } else { "open" };
            text.push_str(&format!("\n- {state}: {}", one_line(&goal.title)));
        }
        vapor(text, now)?;
    }
    let read_to = vapor("Vapor imported the entries above.".into(), now)?;

    if let Some(run) = working {
        let text = "A session was at work when Vapor was updated. It goes on as w1.".into();
        let session = Some(run.to_owned());
        write(Author::Vapor, EntryKind::Note, text, session, None, now)?;
    }
    if let Wake::At { at_secs } = brief.wake
        && at_secs > now
        && status != Status::Archived
    {
        let at = Timestamp::from_millis(at_secs.saturating_mul(1000));
        vapor(format!("It was to go on at {at}, and not before."), now)?;
    }
    if let Some(asked) = disputed.filter(|_| status != Status::Archived) {
        let text = format!(
            "{}\n\nYour devices have different answers to this, so none of them counts.",
            asked.question
        );
        ask_again(conn, host, Some(id.into()), &asked.id, &text, asked.at)?;
    }
    // What the person answered since the last pass, or while the Mission waited for it.
    let mut answers = answered(conn, id)?;
    if let Some(asked) = asked
        && answers.iter().all(|a| a.id != asked.id)
    {
        answers.push(asked);
    }
    for asked in answers {
        if let Some((author, kind, answer)) = asked.answer {
            let text = format!("{}\n\n{answer}", asked.question);
            write(author, kind, text, None, Some(asked.id), asked.at)?;
        }
    }
    conn.execute(
        "UPDATE missions SET read_to=?2,updated=?3 WHERE id=?1",
        &[id.into(), read_to.into(), latest.into()],
    )?;
    Ok(waiting)
}

/// What the program that keeps missions going has to know, as its own
/// `vapor_core::missions::Manager`. A pass that works goes on as the first worker, so nobody
/// starts its work a second time, and its result reaches the log.
fn manager(
    conn: &SqliteConn,
    old: &Old,
    working: Option<&str>,
    check: Option<Secs>,
) -> Result<String, String> {
    let mut manager = serde_json::json!({"look_at": check, "check_at": check});
    if let Some(run) = working {
        let client = "SELECT json_extract(record_json,'$.provider') FROM core_tasks WHERE id=?1";
        let client = conn.query(client, &[run.into()])?;
        // For the pane that it gets if this one fails.
        let model = match client.first().map_or("", |row| row.text(0)) {
            "codex" => Family::Sol,
            "antigravity" => Family::Neon,
            _ => Family::Opus,
        };
        manager["hired"] = 1.into();
        manager["workers"] = serde_json::json!([{
            "name": "w1",
            "model": model,
            "brief": old.brief.instructions,
            "scheduled": matches!(old.brief.wake, Wake::Interval { .. }),
            "stage": "open",
            "panes": 1,
            "session": run,
            "ran": true,
            "owes": true,
        }]);
    }
    Ok(manager.to_string())
}

/// The question that a Mission waits for, unless nobody can answer it any more.
fn waits_for(conn: &SqliteConn, brief: &Brief) -> Result<Option<Asked>, String> {
    match &brief.wake {
        Wake::Question { question_id } => {
            let rows = conn.query(
                "SELECT q.id,q.question,a.answer,q.updated_at_secs,q.answer IS NOT NULL
                 FROM plugin_forum__questions q LEFT JOIN _vapor_mission_answers a ON a.id=q.id
                 WHERE q.id=?1 AND q.project=?2 AND (a.id IS NOT NULL OR q.audience='owner')",
                &[question_id.as_str().into(), brief.project.as_str().into()],
            )?;
            Ok(rows.first().map(in_forum))
        }
        Wake::Event { key } => {
            let id = key.strip_prefix(NEEDS_YOU).and_then(|k| k.split_once('.'));
            let rows = conn.query(
                "SELECT id,coalesce(body,title),resolution,changed/1000 FROM notifications
                 WHERE id=?1",
                &[id.map_or("", |(id, _)| id).into()],
            )?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let answer = match row.get_opt_string(2) {
                None => None,
                Some(end) => {
                    let end = serde_json::from_str(&end).map_err(|e| e.to_string())?;
                    match ending(&end) {
                        None => return Ok(None),
                        answer => answer,
                    }
                }
            };
            Ok(Some(Asked {
                id: row.get_string(0),
                question: row.get_string(1),
                answer,
                disputed: false,
                at: row.get_u64(3),
            }))
        }
        _ => Ok(None),
    }
}

/// The columns are the ID, the question, the answer that counts, its time, and whether there
/// is any answer.
fn in_forum(row: &SqlRow) -> Asked {
    let answer = row.get_opt_string(2);
    Asked {
        id: row.get_string(0),
        question: row.get_string(1),
        disputed: answer.is_none() && row.get_i64(4) != 0,
        answer: answer.map(|a| (Author::Person, EntryKind::Answer, format!("{ANSWER}{a}"))),
        at: row.get_u64(3),
    }
}

/// The answers in Forum that no pass has seen. The view leaves out those that the person's
/// devices don't agree on.
fn answered(conn: &SqliteConn, id: &str) -> Result<Vec<Asked>, String> {
    let rows = conn.query(
        "SELECT q.id,q.question,a.answer,q.updated_at_secs,1 FROM plugin_forum__questions q
         JOIN _vapor_mission_answers a ON a.id=q.id
         WHERE q.author IN (SELECT id FROM mission_runs WHERE mission_id=?1)
           AND q.id NOT IN (SELECT question FROM mission_question_receipts WHERE mission_id=?1)
           AND q.updated_at_secs>=(SELECT max(started) FROM mission_runs WHERE mission_id=?1)
         ORDER BY q.updated_at_secs,q.id",
        &[id.into()],
    )?;
    Ok(rows.iter().map(in_forum).collect())
}

/// The old daemon resolves the shared question without writing the mission log.
/// A pass may already have acted on a pre-import answer. Only move_one knows
/// which of those answers the mission was still waiting for.
/// A question can belong to a mission created here, with no old record at all.
fn move_answers(conn: &SqliteConn) -> Result<(), String> {
    for row in conn.query(
        "SELECT n.mission,n.id,coalesce(n.body,n.title),n.resolution,n.session,n.key
         FROM notifications n JOIN missions m ON m.id=n.mission
         LEFT JOIN _vapor_mission_imports i ON i.id=n.mission
         WHERE n.state='resolved' AND n.need='question' AND n.title<>''
           AND (i.id IS NULL OR n.changed>i.imported*1000)
           AND NOT EXISTS(SELECT 1 FROM mission_log l WHERE l.mission_id=n.mission AND l.request_id=n.id)
         ORDER BY n.changed,n.id",
        &[],
    )? {
        let Ok(end) = row.json::<Resolution>(3) else { continue };
        let session = row.get_opt_string(4);
        if end.reason != Reason::Answered
            || notifications::caller_only(session.as_deref(), row.text(5))
        {
            continue;
        }
        if let Some((author, kind, answer)) = ending(&end) {
            let entry = NewEntry {
                author,
                kind,
                text: format!("{}\n\n{answer}", row.text(2)),
                session,
                key: Some(row.get_string(1)),
            };
            append(conn, row.text(0), &entry, end.at.millis() / 1000)?;
        }
    }
    Ok(())
}

/// Forum writes its answer outside the mission record. Check the outstanding
/// copies even if no mission revision changed. Never replace a local answer.
fn move_forum_answers(conn: &SqliteConn, host: &str, now: Secs) -> Result<(), String> {
    let copies = conn.query(
        "SELECT key,mission,coalesce(body,title) FROM notifications
         WHERE state<>'resolved' AND kind='needs_you' AND need='question' AND signal='manager'
           AND session IS NULL AND (key GLOB 'forum-*' OR key GLOB 'mission/*/ask/forum-*')",
        &[],
    )?;
    for copy in copies {
        let mission = copy.get_opt_string(1);
        let prefix = mission
            .as_deref()
            .map_or_else(|| "forum-".into(), |m| question_key(m, "forum-"));
        let Some(id) = copy.text(0).strip_prefix(&prefix) else {
            continue;
        };
        let Some(row) = conn
            .query_cached(
                "SELECT q.question,a.answer,q.updated_at_secs FROM plugin_forum__questions q
                 JOIN _vapor_mission_answers a ON a.id=q.id AND a.project=q.project
                 WHERE q.id=?1 AND q.audience='owner' AND (?2 IS NULL OR EXISTS (
                     SELECT 1 FROM mission_records o JOIN missions m ON m.id=o.id
                     WHERE o.id=?2 AND o.host=?3 AND o.project=q.project))",
                &[id.into(), mission.clone().into(), host.into()],
            )?
            .pop()
        else {
            continue;
        };
        if row.text(0) != copy.text(2) {
            continue;
        }
        if let Some(mission) = mission {
            let entry = NewEntry {
                author: Author::Person,
                kind: EntryKind::Answer,
                text: format!("{}\n\n{ANSWER}{}", row.text(0), row.text(1)),
                session: None,
                key: Some(id.to_owned()),
            };
            // Leave the question open if the answer cannot be copied in full.
            if entry.text.len() > MAX_TEXT {
                continue;
            }
            append(conn, &mission, &entry, row.get_u64(2))?;
        }
        notifications::clear_in(conn, &by_vapor(host, now), copy.text(0))?;
    }
    Ok(())
}

/// Puts each open question to the person from Forum into Needs you. The Mission that asked it
/// and every Mission that waits for it get one of their own, because an answer goes to one.
fn move_questions(conn: &SqliteConn, host: &str) -> Result<(), String> {
    for row in conn.query(
        "SELECT q.id,q.question,q.created_at_secs,m.id,m.status FROM plugin_forum__questions q
         LEFT JOIN missions m ON m.id IN (
             SELECT mission_id FROM mission_runs WHERE id=q.author
             UNION ALL SELECT id FROM mission_records WHERE project=q.project AND q.id=
                 CASE WHEN json_valid(data)
                 THEN json_extract(data,'$.mission.brief.wake.question_id') END)
         WHERE q.audience='owner' AND q.answer IS NULL ORDER BY q.created_at_secs,q.id,m.id",
        &[],
    )? {
        // Archiving a mission takes its questions back.
        if row.text(4) != "archived" {
            let (mission, at) = (row.get_opt_string(3), row.get_u64(2));
            ask_again(conn, host, mission, row.text(0), row.text(1), at)?;
        }
    }
    Ok(())
}

/// Asks the person a question from Forum. Its key has the old ID, so that happens once.
fn ask_again(
    conn: &SqliteConn,
    host: &str,
    mission: Option<String>,
    id: &str,
    question: &str,
    at: Secs,
) -> Result<(), String> {
    let old = format!("forum-{id}");
    let key = match &mission {
        Some(mission) => question_key(mission, &old),
        None => old.clone(),
    };
    let known = "SELECT 1 FROM notifications WHERE key=?1";
    if !conn.query(known, &[key.as_str().into()])?.is_empty() {
        return Ok(());
    }
    let new = NewQuestion {
        key: old,
        question: question
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .take(vapor_notify::record::MAX_BODY)
            .collect(),
        choices: Vec::new(),
        expires: None,
    };
    let mut content = new.content("");
    content.refs.mission = mission;
    // One that can't be shown stays where it is, and so do its words.
    if content.check().is_ok() {
        let id = notifications::fresh_id()?;
        notifications::open_in(conn, &by_vapor(host, at), &id, &key, content)?;
    }
    Ok(())
}

/// One item for the person, with every Mission that was active and waits now.
fn list_waiting(
    conn: &SqliteConn,
    host: &str,
    waiting: &[String],
    now: Secs,
) -> Result<(), String> {
    const NAMED: usize = 12;
    let title = match waiting.len() {
        1 => "1 mission waits for you to resume it".into(),
        n => format!("{n} missions wait for you to resume them"),
    };
    let mut body = String::from(
        "An active mission goes on by itself until its brief is met. These had no next date, or \
         something has to change first, so nothing starts before you say so:\n",
    );
    for name in waiting.iter().take(NAMED) {
        body.push_str(&format!("\n- {name}"));
    }
    if waiting.len() > NAMED {
        body.push_str(&format!("\n- and {} more", waiting.len() - NAMED));
    }
    body.push_str("\n\nResume or archive each one in the list of missions.");
    review(conn, host, "missions/moved", title, body, now)
}

fn review(
    conn: &SqliteConn,
    host: &str,
    key: &str,
    title: String,
    body: String,
    now: Secs,
) -> Result<(), String> {
    mission_review(conn, host, key, title, body, now, None)
}

#[derive(Default)]
struct Reports {
    new: HashMap<String, Vec<NewEntry>>,
    recovered: Vec<(String, NewEntry)>,
}

const FAILED_REPORT: &str = "author='vapor' AND kind='note' AND session_id IS NULL AND (
    request_id GLOB 'forum-export/*' OR
    (request_id IS NULL AND text GLOB 'What it wrote in Vapor Forum, *, couldn''t be saved: *'))";

/// A saved link names either the original file or a numbered copy. Compare
/// only the last component. The title and the directory can also contain IDs.
fn saved_thread(text: &str) -> Option<&str> {
    let (_, path) = text
        .strip_prefix("What it wrote in Vapor Forum: [")?
        .strip_suffix(".md)")?
        .split_once("](")?;
    let (_, file) = path.rsplit_once(['/', '\\'])?;
    let Some((thread, copy)) = file.split_once('.') else {
        return Some(file);
    };
    (!copy.is_empty() && copy.bytes().all(|b| b.is_ascii_digit())).then_some(thread)
}

/// Older failures named only the title. An import wrote one note per distinct thread,
/// in checkpoint order, before logging the results. Reconstruct that order only when
/// the whole batch agrees with the saved links. Titles can change or repeat.
/// Keep newer failure notes in the sequence so results from a later import
/// cannot join the previous batch. Their keys establish their own identities.
fn earlier_reports(conn: &SqliteConn, host: &str, id: &str) -> Result<Vec<(u64, String)>, String> {
    let rows = conn.query_cached(
        "SELECT l.seq,l.text,r.checkpoint,l.request_id FROM mission_log l
         LEFT JOIN mission_runs r ON r.id=l.session_id AND r.mission_id=l.mission_id AND r.host=?2
         WHERE l.mission_id=?1 AND (
             (l.author='vapor' AND l.kind='note' AND l.session_id IS NULL
              AND (l.request_id IS NULL OR l.request_id GLOB 'forum-export/*')
              AND l.text GLOB 'What it wrote in Vapor Forum[,:]*')
             OR (l.kind IN ('result','problem') AND l.request_id IS NULL AND r.checkpoint IS NOT NULL))
         ORDER BY l.seq",
        &[id.into(), host.into()],
    )?;
    let mut failed = Vec::new();
    let mut rest = rows.as_slice();
    while !rest.is_empty() {
        let (notes, tail) = rest.split_at(rest.iter().take_while(|r| r.text(2).is_empty()).count());
        let (runs, tail) = tail.split_at(tail.iter().take_while(|r| !r.text(2).is_empty()).count());
        rest = tail;
        let mut seen = HashSet::new();
        let ids: Vec<_> = runs
            .iter()
            .flat_map(|r| threads(r.text(2)))
            .filter(|thread| seen.insert(*thread))
            .collect();
        if notes.len() != ids.len()
            || notes.iter().zip(&ids).any(|(note, thread)| {
                let text = note.text(1);
                text.starts_with("What it wrote in Vapor Forum:")
                    && saved_thread(text) != Some(*thread)
            })
        {
            continue;
        }
        for (note, thread) in notes.iter().zip(ids) {
            if note.text(3).is_empty() && note.text(1).starts_with("What it wrote in Vapor Forum,")
            {
                failed.push((note.get_u64(0), thread.to_owned()));
            }
        }
    }
    Ok(failed)
}

/// Only accept an ID from this mission's saved pass on this host.
fn keyed_thread(
    conn: &SqliteConn,
    host: &str,
    id: &str,
    key: &str,
) -> Result<Option<String>, String> {
    let Some((thread, run)) = key
        .strip_prefix("forum-export/")
        .and_then(|k| k.split_once('/'))
    else {
        return Ok(None);
    };
    let checkpoint = conn.query_cached(
        "SELECT r.checkpoint FROM mission_runs r
         JOIN mission_log l ON l.mission_id=r.mission_id AND l.session_id=r.id
         WHERE r.id=?1 AND r.mission_id=?2 AND r.host=?3 AND l.kind IN ('result','problem')",
        &[run.into(), id.into(), host.into()],
    )?;
    Ok(checkpoint
        .iter()
        .any(|r| threads(r.text(0)).any(|t| t == thread))
        .then(|| thread.to_owned()))
}

/// A failed write doesn't prevent the result itself from reaching the log.
/// The recovery note closes that failure in the same transaction as its link.
fn recover_reports(
    conn: &SqliteConn,
    host: &str,
    folder: &Path,
    reports: &mut Reports,
    seen: &mut HashSet<(String, String)>,
) -> Result<(), String> {
    let rows = conn.query(
        &format!(
            "SELECT f.mission_id,f.seq,f.request_id FROM mission_log f
             JOIN mission_records m ON m.id=f.mission_id
             WHERE m.host=?1 AND {FAILED_REPORT} AND NOT EXISTS (
                 SELECT 1 FROM mission_log saved WHERE saved.mission_id=f.mission_id
                 AND saved.request_id='forum-recovered/'||f.seq)
             ORDER BY f.mission_id,f.seq"
        ),
        &[host.into()],
    )?;
    for failures in rows.chunk_by(|a, b| a.text(0) == b.text(0)) {
        let id = failures[0].text(0);
        let mut earlier = if failures.iter().any(|row| row.text(2).is_empty()) {
            earlier_reports(conn, host, id)?
        } else {
            Vec::new()
        };
        // An older binary can save the report after a rollback without naming
        // the failure it resolved. A later save closes all earlier attempts,
        // even if the person has since removed that file.
        let links = conn.query_cached(
            "SELECT seq,text FROM mission_log WHERE mission_id=?1 AND seq>?2
             AND author='vapor' AND kind='note' AND session_id IS NULL
             AND text GLOB 'What it wrote in Vapor Forum: *' ORDER BY seq",
            &[id.into(), failures[0].get_u64(1).into()],
        )?;
        let mut saved = HashMap::new();
        for link in &links {
            if let Some(thread) = saved_thread(link.text(1)) {
                saved.insert(thread, link.get_u64(0));
            }
        }
        // Work backwards so the newest failure owns the single retry for
        // its thread. Put successful notes back in the order of the log.
        let first = reports.recovered.len();
        for row in failures.iter().rev() {
            let seq = row.get_u64(1);
            let thread = if row.text(2).is_empty() {
                // The log is ordered by sequence. Already recovered entries may
                // be absent from the retry list, so look up the exact note.
                earlier
                    .binary_search_by_key(&seq, |entry| entry.0)
                    .ok()
                    .map(|index| std::mem::take(&mut earlier[index].1))
            } else {
                keyed_thread(conn, host, id, row.text(2))?
            };
            if let Some(thread) = thread
                && saved.get(thread.as_str()).is_none_or(|&at| at < seq)
                && seen.insert((id.to_owned(), thread.clone()))
                && let Some(Report::Saved(text)) = report(conn, &folder.join(safe(id)), &thread)?
            {
                let note = report_note(text, Some(format!("forum-recovered/{seq}")));
                reports.recovered.push((id.to_owned(), note));
            }
        }
        reports.recovered[first..].reverse();
    }
    Ok(())
}

fn reports(conn: &SqliteConn, host: &str, folder: &Path) -> Result<Reports, String> {
    let mut reports = Reports::default();
    let mut seen = HashSet::new();
    recover_reports(conn, host, folder, &mut reports, &mut seen)?;
    // The retry notes are complete. Keep the keys to avoid exporting a
    // thread twice when a new pass also mentions it.
    for run in conn.query(
        "SELECT mission_id,checkpoint,id FROM mission_runs r WHERE host=?1 AND checkpoint IS NOT NULL
           AND r.id NOT IN (SELECT session_id FROM mission_log
               WHERE kind IN ('result','problem') AND session_id IS NOT NULL)
         ORDER BY started,rowid",
        &[host.into()],
    )? {
        let mission = run.get_string(0);
        for thread in threads(run.text(1)) {
            if seen.insert((mission.clone(), thread.to_owned()))
                && let Some(line) = report(conn, &folder.join(safe(&mission)), thread)?
            {
                let note = match line {
                    Report::Saved(text) => report_note(text, None),
                    Report::Failed(text) => {
                        report_note(text, Some(format!("forum-export/{thread}/{}", run.text(2))))
                    }
                };
                reports.new.entry(mission.clone()).or_default().push(note);
            }
        }
    }
    Ok(reports)
}

fn report_note(mut text: String, key: Option<String>) -> NewEntry {
    text.truncate(text.floor_char_boundary(MAX_TEXT));
    NewEntry {
        author: Author::Vapor,
        kind: EntryKind::Note,
        text,
        session: None,
        key,
    }
}

/// The Forum threads that a text names, such as `thr-1766448000000-0000-0123456789abcdef`.
fn threads(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("thr-").filter_map(move |(at, _)| {
        let id = &text[at..];
        let end = id.find(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        let thread = id[..end.unwrap_or(id.len())].trim_end_matches('-');
        (thread.len() > "thr-".len()).then_some(thread)
    })
}

enum Report {
    Saved(String),
    Failed(String),
}

fn report(conn: &SqliteConn, folder: &Path, thread: &str) -> Result<Option<Report>, String> {
    use std::io::{Read, Write};

    let title = "SELECT title FROM plugin_forum__threads WHERE id=?1";
    let title = conn.query(title, &[thread.into()])?;
    let Some(title) = title.first().map(|row| one_line(row.text(0))) else {
        return Ok(None);
    };
    let mut text = format!("# {title}\n");
    for post in conn.query(
        "SELECT author,created_at_secs,body FROM plugin_forum__posts
         WHERE thread_id=?1 ORDER BY created_at_secs,id",
        &[thread.into()],
    )? {
        let at = Timestamp::from_millis(post.get_u64(1).saturating_mul(1000));
        let (author, body) = (post.text(0), post.text(2));
        text.push_str(&format!("\n---\n\n**{author}**, {at}\n\n{body}\n"));
    }
    // A pass during rollback can refer to a thread we already exported.
    // Keep that file, including any edits to it.
    let mut path = folder.join(format!("{thread}.md"));
    let saved = private_file::create_dir(folder, true).and_then(|()| {
        let mut n = 1;
        loop {
            match private_file::open(&path, private_file::Create::New) {
                Ok(mut file) => return file.write_all(text.as_bytes()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // The files can have reached disk before the transaction failed.
                    let mut previous = Vec::new();
                    if let Ok(file) = private_file::open_regular(&path)
                        && file
                            .take(text.len() as u64 + 1)
                            .read_to_end(&mut previous)
                            .is_ok()
                        && previous == text.as_bytes()
                    {
                        return Ok(());
                    }
                    n += 1;
                    path = folder.join(format!("{thread}.{n}.md"));
                }
                Err(e) => return Err(e),
            }
        }
    });
    Ok(Some(match saved {
        Ok(()) => Report::Saved(format!(
            "What it wrote in Vapor Forum: [{title}]({})",
            path.display()
        )),
        Err(e) => Report::Failed(format!(
            "What it wrote in Vapor Forum, {title}, couldn't be saved: {e}"
        )),
    }))
}

/// An ID as a file name that never leads out of its folder.
fn safe(id: &str) -> String {
    let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    id.chars().filter(plain).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    include!("old_tests.rs");

    fn ask_day(db: &VaporStore, key: &str) {
        let day = NewQuestion {
            key: key.into(),
            question: "Which day?".into(),
            choices: vec![],
            expires: None,
        };
        db.write_missions(|conn| ask(conn, HOST, "news", &day, NOW))
            .unwrap();
    }

    #[test]
    fn a_forum_answer_during_rollback_closes_every_copy_even_without_a_mission_edit() {
        let dir = TestDir::new("forum-rollback");
        let path = dir.join("vapor.db");
        let db = old_tables(VaporStore::open(&path, HOST).unwrap());
        for id in ["one", "two"] {
            let wake = json!({"kind":"question","question_id":"q-1"});
            mission(&db, id, "active", "Choose a database.", wake);
        }
        let run = pass(&db, "one", 1, Some("Asked."));
        forum_question(&db, "q-1", "owner", &run, None);
        forum_question(&db, "q-2", "owner", "other", None);
        forum_question(&db, "q-3", "owner", &run, None);
        forum_question(&db, "q-4", "owner", &run, None);
        moved(&db);
        assert_eq!(open_items(&db).len(), 5);
        drop(db);

        // Forum updates its own table, leaving the new inbox and mission revision alone.
        let db = VaporStore::open(&path, HOST).unwrap();
        sql(
            &db,
            "UPDATE plugin_forum__questions SET answer='SQLite.', updated_at_secs=?1",
            &[(NOW + 1).into()],
        );
        other_answer(&db, "q-3");
        sql(
            &db,
            "UPDATE plugin_forum__questions SET project='songs' WHERE id='q-4'",
            &[],
        );
        drop(db);

        let db = VaporStore::open(&path, HOST).unwrap();
        moved(&db);
        moved(&db);
        let items = open_items(&db);
        assert_eq!(items.len(), 2);
        for key in ["forum-q-3", "forum-q-4"] {
            assert!(items.iter().any(|item| item.key.ends_with(key)));
        }
        for id in ["one", "two"] {
            let unread = db.managed_mission(id).unwrap().unwrap().unread;
            assert_eq!(unread.len(), 1);
            assert_eq!(unread[0].text, "Is q-1\nright?\n\nAnswer: SQLite.");
            assert_eq!(unread[0].at, NOW + 1);
        }
    }

    #[test]
    fn an_earlier_import_that_counted_the_wake_does_not_pause_an_unchanged_mission() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        moved(&db);
        let before = get(&db, "news");
        let rows = db
            .read_missions(|conn| conn.query("SELECT data FROM mission_records", &[]))
            .unwrap();
        let ledger: Value = rows[0].json(0).unwrap();
        let old = format!(
            "{:x}",
            Sha256::digest(ledger["mission"]["brief"].to_string())
        );
        sql(
            &db,
            "UPDATE _vapor_mission_imports SET brief=?1",
            &[old.into()],
        );
        moved(&db);
        assert_eq!(get(&db, "news"), before);
        assert!(open_items(&db).is_empty());
    }

    #[test]
    fn a_pass_that_finished_during_rollback_keeps_its_result_once() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        pass(&db, "news", 1, Some("First page."));
        let second = pass(&db, "news", 2, None);
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.active_run_id',?1)",
            &[second.as_str().into()],
        );
        moved(&db);
        sql(
            &db,
            "UPDATE mission_runs SET checkpoint=json_object('result','Second page.',
             'next_wake',json_object('kind','manual')) WHERE id=?1",
            &[second.as_str().into()],
        );
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,
            '$.mission.revision',5,'$.mission.active_run_id',NULL,
            '$.mission.brief.wake',json_extract((SELECT checkpoint FROM mission_runs WHERE id=?1),
                '$.next_wake'))",
            &[second.as_str().into()],
        );
        moved(&db);
        let after = get(&db, "news");
        assert_eq!(after.mission.status, Status::Paused);
        let line = &after.mission.status_line;
        assert!(
            line.contains("imported mission") && !line.contains("brief changed"),
            "{line}"
        );
        let results: Vec<_> = after
            .log
            .iter()
            .filter(|e| e.kind == EntryKind::Result)
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(results, ["First page.", "Second page."]);
        let unread = db.managed_mission("news").unwrap().unwrap().unread;
        assert!(unread.iter().any(|line| line.text == "Second page."));
        moved(&db);
        assert_eq!(get(&db, "news"), after);
    }

    #[test]
    fn a_later_report_keeps_the_first_export_and_survives_an_interrupted_import() {
        let dir = TestDir::new("report-rollback");
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        pass(&db, "news", 1, Some("Posted to thr-1."));
        sql(&db, "INSERT INTO plugin_forum__threads(id,project,title,status,created_by,hlc,
                   created_at_secs,updated_at_secs) VALUES('thr-1','books','News','open','a','',1,1)", &[]);
        let update = || db.move_old_missions(HOST, Some(&dir), NOW);
        update().unwrap();
        let first = dir.join("news/thr-1.md");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "# News\n");
        pass(&db, "news", 2, Some("Added to thr-1."));
        sql(
            &db,
            "INSERT INTO plugin_forum__posts(id,thread_id,project,author,body,hlc,created_at_secs)
                  VALUES('p','thr-1','books','a','New page.','',2)",
            &[],
        );
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.revision',7)",
            &[],
        );
        sql(
            &db,
            "CREATE TRIGGER interrupt BEFORE INSERT ON mission_log
                  BEGIN SELECT raise(ABORT,'interrupted'); END",
            &[],
        );
        assert!(update().is_err());
        sql(&db, "DROP TRIGGER interrupt", &[]);
        update().unwrap();
        update().unwrap();
        assert_eq!(std::fs::read_to_string(first).unwrap(), "# News\n");
        let second = dir.join("news/thr-1.2.md");
        assert!(
            std::fs::read_to_string(second)
                .unwrap()
                .contains("New page.")
        );
        assert_eq!(std::fs::read_dir(dir.join("news")).unwrap().count(), 2);
        let log = get(&db, "news").log;
        assert_eq!(
            log.iter()
                .filter(|line| line.text.contains("thr-1.2.md"))
                .count(),
            1
        );
    }

    #[test]
    fn ending_a_mission_during_rollback_archives_it_and_withdraws_its_questions() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        moved(&db);
        ask_day(&db, "day");
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,
            '$.mission.revision',5,'$.mission.status','ended')",
            &[],
        );
        moved(&db);
        let archived = get(&db, "news");
        assert_eq!(archived.mission.status, Status::Archived);
        assert_eq!(archived.mission.check_at, None);
        assert!(open_items(&db).is_empty());
        moved(&db);
        assert_eq!(get(&db, "news"), archived);
    }

    #[test]
    fn retry_after_interruption_still_notices_a_new_revision_with_the_same_status() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        moved(&db);
        // Resume and pause on 0.7.85. Only the revision differs.
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.revision',6)",
            &[],
        );
        sql(
            &db,
            "CREATE TRIGGER interrupt BEFORE INSERT ON _vapor_mission_imports
                  BEGIN SELECT raise(ABORT,'interrupted'); END",
            &[],
        );
        assert!(db.move_old_missions(HOST, None, NOW).is_err());
        assert!(open_items(&db).is_empty());
        sql(&db, "DROP TRIGGER interrupt", &[]);
        moved(&db);
        assert_eq!(get(&db, "news").mission.status, Status::Paused);
        assert_eq!(open_items(&db).len(), 1);
    }

    #[test]
    fn an_old_edit_pauses_once_and_never_overwrites_the_new_brief() {
        for has_revision in [true, false] {
            let db = before();
            mission(&db, "news", "active", "Write the news.", daily());
            if !has_revision {
                sql(
                    &db,
                    "UPDATE mission_records SET data=json_remove(data,'$.mission.revision')",
                    &[],
                );
            }
            moved(&db);
            moved(&db);
            assert_eq!(get(&db, "news").mission.status, Status::Active);
            sql(
                &db,
                "UPDATE mission_records SET data=json_set(data,
                '$.mission.brief.instructions','Read the news.')",
                &[],
            );
            if has_revision {
                sql(
                    &db,
                    "UPDATE mission_records SET data=json_set(data,'$.mission.revision',5)",
                    &[],
                );
            }
            moved(&db);
            let paused = get(&db, "news").mission;
            assert_eq!((paused.status, paused.check_at), (Status::Paused, None));
            assert_eq!(paused.brief, "Write the news.");
            let items = open_items(&db);
            assert_eq!(items.len(), 1);
            let body = items[0].content.body.as_deref().unwrap();
            assert!(body.contains("brief changed"), "{body}");
            db.set_mission(HOST, "news", MissionAct::Resume, NOW)
                .unwrap();
            moved(&db);
            assert_eq!(get(&db, "news").mission.status, Status::Active);
            assert_eq!(open_items(&db), items);
        }
    }

    #[test]
    fn a_daily_mission_waits_for_review_when_its_spare_capacity_limits_are_gone() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.brief.spare_capacity',
            json_object('interactive_reserve_microfuel',20000000,'within_secs',3600))",
            &[],
        );
        moved(&db);
        let m = get(&db, "news").mission;
        assert_eq!((m.status, m.check_at), (Status::Paused, None));
        assert_eq!(manager(&db, "news")["check_at"], Value::Null);
        let items = open_items(&db);
        assert_eq!(items.len(), 1);
        let body = items[0].content.body.as_deref().unwrap();
        assert!(body.contains("reserve") && body.contains("reset"), "{body}");
        db.set_mission(HOST, "news", MissionAct::Resume, NOW)
            .unwrap();
        moved(&db);
        assert_eq!(get(&db, "news").mission.status, Status::Active);
    }

    // [queue.answer-once]
    #[test]
    fn a_worker_dismissal_reaches_the_manager_once_but_a_reply_after_reset_does_not() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        moved(&db);
        for (id, reset) in [("ntf_a", false), ("ntf_b", true)] {
            let mut content = NewQuestion {
                key: id.into(),
                question: "Which day?".into(),
                choices: vec![],
                expires: None,
            }
            .content("news");
            content.refs.session = Some("worker".into());
            db.open_notification(
                by_vapor(HOST, NOW),
                id,
                &format!("session/worker/ask/{id}"),
                content,
            )
            .unwrap()
            .unwrap();
            if reset {
                db.reset_session_asks(
                    by_vapor(HOST, NOW),
                    "worker",
                    &BTreeSet::from([id.to_owned()]),
                )
                .unwrap();
                let given = Given {
                    action: "reply".into(),
                    text: Some("Friday.".into()),
                    value: None,
                };
                db.notification_step(
                    by_vapor(HOST, NOW + 1),
                    id,
                    &Step::Answer { given, seen: None },
                )
                .unwrap()
                .unwrap();
                continue;
            }
            // During rollback the old daemon only updates the notification.
            let end = Resolution {
                reason: Reason::Answered,
                action: Some("dismiss".into()),
                text: None,
                value: None,
                at: Timestamp::from_millis((NOW + 1) * 1000),
            };
            sql(
                &db,
                "UPDATE notifications SET state='resolved',resolution=?1,changed=?2 WHERE id=?3",
                &[
                    serde_json::to_string(&end).unwrap().into(),
                    end.at.millis().into(),
                    id.into(),
                ],
            );
        }
        db.move_old_missions(HOST, None, NOW + DAY).unwrap();
        db.move_old_missions(HOST, None, NOW + 2 * DAY).unwrap();
        let unread = db.managed_mission("news").unwrap().unwrap().unread;
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].session.as_deref(), Some("worker"));
        assert_eq!(
            unread[0].text,
            "Which day?\n\nThe person closed this question without an answer."
        );
    }

    #[test]
    fn an_answer_during_rollback_reaches_the_manager_once_per_question() {
        let db = before();
        mission(&db, "news", "active", "Write the news.", daily());
        moved(&db);
        ask_day(&db, "first");
        ask_day(&db, "second");
        let items = open_items(&db);
        assert_eq!(items.len(), 2);
        // The old daemon resolves the shared notification without writing the new log.
        let end = Resolution {
            reason: Reason::Answered,
            action: Some("reply".into()),
            value: None,
            text: Some("Friday.".into()),
            at: Timestamp::from_millis((NOW + 1) * 1000),
        };
        sql(
            &db,
            "UPDATE notifications SET state='resolved',resolution=?1,changed=?2",
            &[
                serde_json::to_string(&end).unwrap().into(),
                end.at.millis().into(),
            ],
        );
        // Exercise a stored marker independently of the note written on new imports.
        sql(
            &db,
            "UPDATE mission_log SET text='Entries above were written for the old version.'
             WHERE mission_id='news' AND author='vapor' AND kind='note'
             AND text='Vapor imported the entries above.'",
            &[],
        );
        // Earlier builds kept the import time only in the log. Recover it even
        // when a change during rollback also updates the saved revision.
        db.write_missions(|conn| {
            conn.exec_batch(
                "DROP TABLE _vapor_mission_imports;
             CREATE TABLE _vapor_mission_imports(
                 id TEXT PRIMARY KEY, version TEXT NOT NULL, brief TEXT NOT NULL);
             INSERT INTO _vapor_mission_imports VALUES('news','earlier','earlier');",
            )
        })
        .unwrap();
        db.move_old_missions(HOST, None, NOW + DAY).unwrap();
        db.move_old_missions(HOST, None, NOW + 2 * DAY).unwrap();
        let mut unread = db.managed_mission("news").unwrap().unwrap().unread;
        unread.retain(|e| e.kind == EntryKind::Answer);
        assert_eq!(unread.len(), 2);
        assert!(
            unread
                .iter()
                .all(|e| e.text == "Which day?\n\nAnswer: Friday.")
        );
        // The manager sees the answer. The log keeps the notification ID.
        let log = get(&db, "news").log;
        for item in items {
            let line = log
                .iter()
                .find(|e| e.key.as_ref() == Some(&item.id))
                .unwrap();
            assert_eq!(line.at, NOW + 1);
        }
    }
}
