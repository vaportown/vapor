// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Brings each Mission from before 0.8 into the new tables, once.
//!
//! Keep the old tables for rollback, with the missions we took over paused there.
//! This file goes together with those tables.

use super::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vapor_os::private_file;
use vapor_proto::home::Family;

const DAY: u64 = 86_400;
/// The manager may rest this long. It takes a later check for the mistake of a wrong clock.
const LATEST: u64 = 7 * DAY;
const NO_DATE: &str =
    "It had no next date, so it waits for you. Resume it, and it goes on: vapor mission resume";
const FORUM: &str = "Its brief names Vapor Forum, which is gone. Change the brief in its chat, \
                     then resume it: vapor mission resume";
const DISPUTED: &str = "Your devices have different answers to its question. Answer it again, \
                        then resume it: vapor mission resume";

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

impl VaporStore {
    /// Brings over every old Mission and every open question to the person that isn't here yet.
    /// `folder` gets what a mission wrote in Forum. Each start also pauses old schedules
    /// resumed since the last update. An unreadable Mission stays behind with a warning.
    pub fn move_old_missions(
        &self,
        host: &str,
        folder: Option<&Path>,
        now: Secs,
    ) -> Result<Vec<String>, String> {
        if !self.read_missions(|conn| has_table(conn, "mission_records"))? {
            return Ok(Vec::new());
        }
        // Files take a while, and nobody else can write to the database during a transaction.
        let files = match folder {
            Some(folder) => self.read_missions(|conn| reports(conn, host, folder))?,
            None => BTreeMap::new(),
        };
        self.write_missions(|conn| {
            let (mut waiting, mut unread) = (Vec::new(), Vec::new());
            for row in conn.query(
                "SELECT id,data FROM mission_records o
                 WHERE host=?1 AND NOT EXISTS(SELECT 1 FROM missions m WHERE m.id=o.id)
                 ORDER BY id",
                &[host.into()],
            )? {
                let files = files.get(row.text(0)).map_or(&[][..], Vec::as_slice);
                match row.json::<Ledger>(1) {
                    Ok(old) => waiting.extend(move_one(conn, host, &old.mission, files, now)?),
                    Err(e) => {
                        unread.push(format!("The Mission {} can't be read: {e}", row.text(0)))
                    }
                }
            }
            move_questions(conn, host)?;
            if !waiting.is_empty() {
                list_waiting(conn, host, &waiting, now)?;
            }
            pause_old(conn, host)?;
            Ok(unread)
        })
    }
}

/// A rollback may have resumed an old mission since the first move. On every
/// start clear both the dates 0.7 reads and the status it uses to rebuild them.
fn pause_old(conn: &SqliteConn, host: &str) -> Result<(), String> {
    let paused = conn.query(
        "UPDATE mission_records SET data=json_set(data,'$.mission.status','paused'),
             due=NULL,affordable_at=NULL,waiting_question=NULL
         WHERE host=?1 AND CASE WHEN json_valid(data) THEN json_extract(data,'$.mission.status') END='active'
           AND EXISTS(SELECT 1 FROM missions m WHERE m.id=mission_records.id)
         RETURNING id,json_extract(data,'$.mission.active_run_id')",
        &[host.into()],
    )?;
    for row in paused {
        if let Some(run) = row.get_opt_string(1) {
            release_unclaimed(conn, host, row.text(0), &run)?;
        }
    }
    Ok(())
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

/// Returns the name of a Mission that was active and comes over paused.
fn move_one(
    conn: &SqliteConn,
    host: &str,
    old: &Old,
    files: &[String],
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
    let (status, line, waiting) = match old.status {
        Was::Ended => (Status::Archived, "", None),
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
        vapor(file.clone(), created)?;
    }
    let text = brief.instructions.clone();
    write(Author::Person, EntryKind::Brief, text, None, None, created)?;
    for run in &runs {
        let Some(result) = run.get_opt_string(2) else {
            continue;
        };
        // Vapor wrote this one itself, when a session ended without a result.
        let lost = result.contains("session exited before recording its checkpoint");
        let (author, kind) = if lost {
            (Author::Vapor, EntryKind::Problem)
        } else {
            (Author::Worker, EntryKind::Result)
        };
        let session = Some(run.get_string(0));
        write(author, kind, result, session, None, run.get_u64(1))?;
    }
    if !old.goals.is_empty() {
        let mut text = String::from("Its goals:");
        for goal in &old.goals {
            let state = if goal.done { "done" } else { "open" };
            text.push_str(&format!("\n- {state}: {}", one_line(&goal.title)));
        }
        vapor(text, now)?;
    }
    let read_to = vapor(
        "Entries above were written for the old version.".into(),
        now,
    )?;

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
        answer: answer.map(|a| (Author::Person, EntryKind::Answer, format!("Answer: {a}"))),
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
    let content = Content {
        kind: Kind::NeedsYou,
        need: Some(Need::Review),
        origin: Origin {
            how: How::Declared,
            signal: "upgrade".into(),
        },
        urgency: Urgency::Active,
        title,
        body: Some(body),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![RequestAction {
                id: "dismiss".into(),
                label: "Dismiss".into(),
                surfaces: Vec::new(),
            }],
            answer_path: AnswerPath::Mailbox,
            answer_action: None,
            purpose: None,
            expires: None,
        }),
        group: None,
        refs: Refs::default(),
    };
    content.check()?;
    let id = notifications::fresh_id()?;
    notifications::open_in(conn, &by_vapor(host, now), &id, "missions/moved", content).map(drop)
}

/// Writes each Forum thread that a result names to a file. Returns the log lines that link
/// the files, for each Mission that isn't here yet.
fn reports(
    conn: &SqliteConn,
    host: &str,
    folder: &Path,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let (mut lines, mut seen) = (BTreeMap::<_, Vec<_>>::new(), BTreeSet::new());
    for run in conn.query(
        "SELECT mission_id,checkpoint FROM mission_runs r WHERE host=?1 AND checkpoint IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM missions m WHERE m.id=r.mission_id)
         ORDER BY started,rowid",
        &[host.into()],
    )? {
        let mission = run.get_string(0);
        for thread in threads(run.text(1)) {
            if seen.insert((mission.clone(), thread.to_owned()))
                && let Some(line) = report(conn, &folder.join(safe(&mission)), thread)?
            {
                lines.entry(mission.clone()).or_default().push(line);
            }
        }
    }
    Ok(lines)
}

/// The Forum threads that a text names, such as `thr-1766448000000-0000-0123456789abcdef`.
fn threads(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("thr-").map(move |(at, _)| {
        let id = &text[at..];
        let end = id.find(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        id[..end.unwrap_or(id.len())].trim_end_matches('-')
    })
}

fn report(conn: &SqliteConn, folder: &Path, thread: &str) -> Result<Option<String>, String> {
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
    let path = folder.join(format!("{thread}.md"));
    // A move that was cut short leaves its files behind.
    let _ = std::fs::remove_file(&path);
    let saved = private_file::create_dir(folder, true)
        .and_then(|()| private_file::open(&path, private_file::Create::New))
        .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()));
    Ok(Some(match saved {
        Ok(()) => format!(
            "What it wrote in Vapor Forum: [{title}]({})",
            path.display()
        ),
        Err(e) => format!("What it wrote in Vapor Forum, {title}, couldn't be saved: {e}"),
    }))
}

/// An ID as a file name that never leads out of its folder.
fn safe(id: &str) -> String {
    let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    id.chars().filter(plain).collect()
}

/// The text as a title: one line, and not too long.
fn one_line(text: &str) -> String {
    let words: Vec<_> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    let end = line.char_indices().nth(vapor_notify::record::MAX_TITLE);
    end.map_or(line.clone(), |(end, _)| line[..end].into())
}

#[cfg(test)]
#[path = "old_tests.rs"]
mod tests;
