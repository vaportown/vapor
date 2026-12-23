// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Brings each Mission from before 0.8 into the new tables, once.
//!
//! It only reads the old tables, so the version before can still open the database and use
//! them. This file goes together with those tables.

use super::*;
use serde::Deserialize;
use std::path::Path;
use vapor_os::private_file;

const DAY: u64 = 86_400;
const NO_DATE: &str =
    "It had no next date, so it waits for you. Resume it, and it goes on: vapor mission resume";
const FORUM: &str = "Its brief names Vapor Forum, which is gone. Change the brief in its chat, \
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
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Was {
    Active,
    Paused,
    Ended,
}

#[derive(Deserialize)]
struct Brief {
    title: String,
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
    at: Secs,
}

impl VaporStore {
    /// Brings over every old Mission and every open question to the person that isn't here yet.
    /// `folder` gets what a mission wrote in Forum. Doing it again changes nothing. Returns a
    /// line for each Mission that couldn't be read. That one stays where it was.
    pub fn move_old_missions(
        &self,
        host: &str,
        folder: Option<&Path>,
        now: Secs,
    ) -> Result<Vec<String>, String> {
        self.write_missions(|conn| {
            // A new database has none of these tables.
            let had = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN (
                'mission_records', 'mission_runs', 'mission_question_receipts',
                'plugin_forum__questions', 'plugin_forum__threads', 'plugin_forum__posts')";
            if conn.query(had, &[])?.first().map(|row| row.get_i64(0)) != Some(6) {
                return Ok(Vec::new());
            }
            let (mut waiting, mut unread) = (Vec::new(), Vec::new());
            for row in conn.query(
                "SELECT id,data FROM mission_records o
                 WHERE host=?1 AND NOT EXISTS(SELECT 1 FROM missions m WHERE m.id=o.id)
                 ORDER BY id",
                &[host.into()],
            )? {
                match row.json::<Ledger>(1) {
                    Ok(old) => waiting.extend(move_one(conn, &old.mission, folder, now)?),
                    Err(e) => {
                        unread.push(format!("The Mission {} can't be read: {e}", row.text(0)))
                    }
                }
            }
            move_questions(conn, host)?;
            if !waiting.is_empty() {
                list_waiting(conn, host, &waiting, now)?;
            }
            Ok(unread)
        })
    }
}

/// Returns the name of a Mission that was active and comes over paused.
fn move_one(
    conn: &SqliteConn,
    old: &Old,
    folder: Option<&Path>,
    now: Secs,
) -> Result<Option<String>, String> {
    let (id, brief) = (old.id.as_str(), &old.brief);
    let asked = waits_for(conn, &brief.wake)?;
    let (every, run_at) = match brief.wake {
        Wake::Interval {
            every_secs,
            next_at_secs,
        } => (Some(every_secs.clamp(60, 366 * DAY)), Some(next_at_secs)),
        _ => (None, None),
    };
    let next = match (&brief.wake, &asked) {
        (Wake::At { at_secs }, _) => Some(*at_secs),
        (_, Some(asked)) if asked.answer.is_none() => Some(now + DAY),
        (_, Some(_)) => Some(now),
        _ => run_at,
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
        Was::Active if next.is_none() => (Status::Paused, NO_DATE, Some(title.clone())),
        Was::Active => (Status::Active, "", None),
    };

    let runs = conn.query(
        "SELECT id,started,json_extract(checkpoint,'$.result') FROM mission_runs
         WHERE mission_id=?1 ORDER BY started,rowid",
        &[id.into()],
    )?;
    let created = runs.first().map_or(now, |run| run.get_u64(1));
    let latest = runs.last().map_or(now, |run| run.get_u64(1));
    conn.execute(
        "INSERT INTO missions(id,title,brief,folder,status,status_line,check_at,every_secs,run_at,
                              max_workers,created,updated)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)",
        &[
            id.into(),
            title.into(),
            brief.instructions.as_str().into(),
            brief.cwd.as_str().into(),
            word(&status)?.into(),
            line.into(),
            or_null(next.filter(|_| status == Status::Active)),
            or_null(every),
            or_null(run_at),
            u64::from(MAX_WORKERS).into(),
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
    for report in reports(conn, id, folder)? {
        vapor(report, created)?;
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

/// The question that a Mission waits for, unless nobody can answer it any more.
fn waits_for(conn: &SqliteConn, wake: &Wake) -> Result<Option<Asked>, String> {
    match wake {
        Wake::Question { question_id } => {
            let rows = conn.query(
                "SELECT id,question,answer,updated_at_secs FROM plugin_forum__questions
                 WHERE id=?1 AND (answer IS NOT NULL OR audience='owner')",
                &[question_id.as_str().into()],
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
                at: row.get_u64(3),
            }))
        }
        _ => Ok(None),
    }
}

fn in_forum(row: &SqlRow) -> Asked {
    let answer = row.get_opt_string(2);
    Asked {
        id: row.get_string(0),
        question: row.get_string(1),
        answer: answer.map(|a| (Author::Person, EntryKind::Answer, format!("Answer: {a}"))),
        at: row.get_u64(3),
    }
}

/// The answers in Forum that no pass has seen.
fn answered(conn: &SqliteConn, id: &str) -> Result<Vec<Asked>, String> {
    let rows = conn.query(
        "SELECT id,question,answer,updated_at_secs FROM plugin_forum__questions
         WHERE answer IS NOT NULL
           AND author IN (SELECT id FROM mission_runs WHERE mission_id=?1)
           AND id NOT IN (SELECT question FROM mission_question_receipts WHERE mission_id=?1)
           AND updated_at_secs>=(SELECT max(started) FROM mission_runs WHERE mission_id=?1)
         ORDER BY updated_at_secs,id",
        &[id.into()],
    )?;
    Ok(rows.iter().map(in_forum).collect())
}

/// Puts each open question to the person from Forum into Needs you. Its key has the old ID,
/// so it is asked once.
fn move_questions(conn: &SqliteConn, host: &str) -> Result<(), String> {
    for row in conn.query(
        "SELECT q.id,q.question,q.created_at_secs,m.id,m.status FROM plugin_forum__questions q
         LEFT JOIN missions m ON m.id=coalesce(
             (SELECT mission_id FROM mission_runs WHERE id=q.author),
             (SELECT id FROM mission_records
              WHERE json_extract(data,'$.mission.brief.wake.question_id')=q.id))
         WHERE q.audience='owner' AND q.answer IS NULL ORDER BY q.created_at_secs,q.id",
        &[],
    )? {
        let old = format!("forum-{}", row.text(0));
        let mission = row.get_opt_string(3);
        let key = match &mission {
            // Archiving a mission takes its questions back.
            Some(_) if row.text(4) == "archived" => continue,
            Some(mission) => question_key(mission, &old),
            None => old.clone(),
        };
        let known = conn.query(
            "SELECT 1 FROM notifications WHERE key=?1",
            &[key.as_str().into()],
        )?;
        if !known.is_empty() {
            continue;
        }
        let new = NewQuestion {
            key: old,
            question: row
                .text(1)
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
            let then = by_vapor(host, row.get_u64(2));
            notifications::open_in(conn, &then, &notifications::fresh_id()?, &key, content)?;
        }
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
         their brief names something that is gone, so nothing starts before you say so:\n",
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

/// Writes each Forum thread that a result names to a file, and returns the lines that link
/// them.
fn reports(conn: &SqliteConn, id: &str, folder: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(folder) = folder else {
        return Ok(Vec::new());
    };
    let threads = conn.query(
        "SELECT id,title FROM plugin_forum__threads t WHERE EXISTS(
             SELECT 1 FROM mission_runs WHERE mission_id=?1 AND instr(checkpoint,t.id))
         ORDER BY created_at_secs,id",
        &[id.into()],
    )?;
    let safe = |id: &str| -> String {
        let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        id.chars().filter(plain).collect()
    };
    let folder = folder.join(safe(id));
    let mut lines = Vec::new();
    for thread in &threads {
        let title = one_line(thread.text(1));
        let mut text = format!("# {title}\n");
        for post in conn.query(
            "SELECT author,created_at_secs,body FROM plugin_forum__posts
             WHERE thread_id=?1 ORDER BY created_at_secs,id",
            &[thread.text(0).into()],
        )? {
            let at = Timestamp::from_millis(post.get_u64(1).saturating_mul(1000));
            let (author, body) = (post.text(0), post.text(2));
            text.push_str(&format!("\n---\n\n**{author}**, {at}\n\n{body}\n"));
        }
        let path = folder.join(format!("{}.md", safe(thread.text(0))));
        // A move that was cut short leaves its files behind.
        let _ = std::fs::remove_file(&path);
        let saved = private_file::create_dir(&folder, true)
            .and_then(|()| private_file::open(&path, private_file::Create::New))
            .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()));
        lines.push(match saved {
            Ok(()) => format!(
                "What it wrote in Vapor Forum: [{title}]({})",
                path.display()
            ),
            Err(e) => format!("What it wrote in Vapor Forum, {title}, couldn't be saved: {e}"),
        });
    }
    Ok(lines)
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
