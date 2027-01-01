// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.chat] The notification and its single-use edit share a transaction.
//! A notification's words, including words supplied by a session, never become an edit.

use super::*;
use sha2::{Digest, Sha256};

fn key(id: &str) -> String {
    format!("mission/{id}/edit")
}

// The manager advances revision on every look. Only a change to the configuration
// under review invalidates a decision. The digest also covers writes by older builds.
fn base(m: &MissionRecord) -> Result<String, String> {
    let fields = serde_json::to_vec(&(
        &m.title,
        &m.folder,
        &m.brief,
        m.brief_revision,
        m.status,
        m.every_secs,
        m.run_at,
        m.max_workers,
        &m.models,
        m.limit,
        m.auto_stop,
    ))
    .map_err(|e| e.to_string())?;
    Ok(format!("{:x}", Sha256::digest(fields)))
}

// Keep the changed lines, including blank lines and the final newline. Quote each
// one so a brief can't insert a heading, terminal escape, or direction override.
fn brief_delta(old: &str, new: &str, lines: &mut Vec<String>) {
    let old: Vec<_> = old.split('\n').collect();
    let new: Vec<_> = new.split('\n').collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    lines.push(format!("Brief from line {}", start + 1));
    for (mark, words) in [("-", old), ("+", new)] {
        for (i, line) in words[start..words.len() - end].iter().enumerate() {
            let number = start + i + 1;
            lines.push(format!("{number} {mark} {line:?}"));
        }
    }
}

fn utc(conn: &SqliteConn, at: Secs) -> Result<String, String> {
    let row = conn.query_cached("SELECT datetime(?1,'unixepoch')", &[at.into()])?;
    let date = row[0].text(0);
    if date.is_empty() {
        return Err("Choose a date Vapor can display in the mission review.".into());
    }
    Ok(format!("{date} UTC"))
}

fn stop(conn: &SqliteConn, policy: Option<StopPolicy>) -> Result<String, String> {
    use std::fmt::Write;

    let Some(policy) = policy else {
        return Ok("off".into());
    };
    let mut words = String::from("when done");
    if let Some(n) = policy.max_checks {
        let unit = if n == 1 { "check" } else { "checks" };
        write!(words, ", at most {n} {unit}").unwrap();
    }
    if let Some(at) = policy.until {
        words.push_str(", until ");
        words.push_str(&utc(conn, at)?);
    }
    Ok(words)
}

fn schedule(conn: &SqliteConn, when: Schedule) -> Result<String, String> {
    let Schedule::Every { secs, next } = when else {
        return Ok("off".into());
    };
    let (unit, scale) = [
        (86400, "day"),
        (3600, "hour"),
        (60, "minute"),
        (1, "second"),
    ]
    .into_iter()
    .find(|(n, _)| secs.is_multiple_of(*n))
    .unwrap();
    let count = secs / unit;
    let suffix = if count == 1 { "" } else { "s" };
    Ok(format!(
        "every {count} {scale}{suffix}, next {}",
        utc(conn, next)?
    ))
}

fn preview(conn: &SqliteConn, m: &MissionRecord, edit: &Edit) -> Result<String, String> {
    let Edit {
        plan: None,
        title,
        brief,
        schedule: when,
        max_workers,
        folder: None,
        models: None,
        limit: None,
        auto_stop,
        require_checks: None,
    } = edit
    else {
        return Err("A session can ask to change the title, brief, schedule, worker count, or auto-stop. Leave out other settings.".into());
    };
    let mut lines = vec![format!("Saved title {:?} ({})", m.title, m.id)];
    if let Some(change) = auto_stop {
        let next = change.apply(m.auto_stop);
        if next != m.auto_stop {
            if next.is_some() {
                let (_, plan) = saved_plan(conn, &m.id)?;
                check_plan_stop(&plan, next)?;
            }
            lines.push(format!(
                "Auto-stop {} → {}",
                stop(conn, m.auto_stop)?,
                stop(conn, next)?
            ));
            if next.is_none() {
                lines.push("Work can continue after the brief is met. Any report deadline and fuel limit stay in effect.".into());
            } else if next.is_some_and(|policy| policy.max_checks.is_some()) {
                lines.push("Vapor restarts the check count.".into());
            }
            if m.status == Status::Paused && m.auto_stop.is_some() {
                lines.push("Vapor closes any pending auto-stop question.".into());
            }
        }
    }
    if let Some(name) = title
        && name.trim() != m.title
    {
        lines.push(format!("Proposed title {:?}", name.trim()));
    }
    if let Some(n) = max_workers
        && *n != m.max_workers
    {
        lines.push(format!("Workers {} → {n}", m.max_workers));
    }
    if let Some(when) = when {
        let old = match (m.every_secs, m.run_at) {
            (Some(secs), Some(next)) => Schedule::Every { secs, next },
            _ => Schedule::Off,
        };
        if old != *when {
            lines.push(format!(
                "Schedule {} → {}",
                schedule(conn, old)?,
                schedule(conn, *when)?
            ));
        }
    }
    if let Some(brief) = brief
        && *brief != m.brief
    {
        let (_, plan) = saved_plan(conn, &m.id)?;
        lines.push("Changing the brief clears tracked objectives and resets watch rules and waits. Vapor keeps the mission log.".into());
        if let Some(rules) = plan.watches
            && (!rules.watch.is_empty() || !rules.wait.is_empty())
        {
            lines.push(if rules.wait.is_empty() {
                "Vapor restarts the watch rules in the saved plan.".into()
            } else {
                "Vapor restarts the rules in the saved plan, including waits that already fired."
                    .into()
            });
        }
        if m.done {
            lines.push("Vapor marks the mission unfinished.".into());
        }
        brief_delta(&m.brief, brief, &mut lines);
    }
    if lines.len() == 1 {
        return Err("The mission already has those settings.".into());
    }
    if m.status == Status::Paused {
        lines.push("The mission stays paused.".into());
    }
    Ok(lines.join("\n"))
}

fn permission(
    id: &str,
    session: &str,
    edit: &Edit,
    words: String,
    now: Secs,
) -> Result<Content, String> {
    let expires = now.saturating_add(86400);
    let expires = match edit.schedule {
        Some(Schedule::Every { next, .. }) => expires.min(next),
        _ => expires,
    };
    let expires = match edit.auto_stop {
        Some(AutoStop::WhenDone {
            until: Some(Bound::Set(at)),
            ..
        }) => expires.min(at),
        _ => expires,
    };
    const TOO_LONG: &str =
        "Split the brief into smaller edits so the person can review every line.";
    let max = vapor_notify::record::MAX_BODY;
    let (body, detail) = if let Some((i, _)) = words.char_indices().nth(max) {
        let cut = words[..i].rfind('\n').ok_or(TOO_LONG)?;
        (words[..cut].to_owned(), Some(words[cut + 1..].to_owned()))
    } else {
        (words, None)
    };
    if detail.as_ref().is_some_and(|s| s.chars().count() > max) {
        return Err(TOO_LONG.into());
    }
    let content = Content {
        need: Need::Permission,
        origin: Origin {
            how: How::Declared,
            signal: "mission_edit".into(),
        },
        urgency: Urgency::Active,
        title: "Apply this mission edit?".into(),
        body: Some(body),
        detail,
        request: Some(Request {
            answer: None,
            answer_path: AnswerPath::Mailbox,
            expires: Some(Timestamp::from_secs(expires)),
            actions: [("allow_once", "Allow once"), ("reject_once", "Reject")]
                .into_iter()
                .map(|(id, label)| RequestAction {
                    id: id.into(),
                    label: label.into(),
                    surfaces: vec![vapor_notify::TERMINAL.into()],
                })
                .collect(),
        }),
        group: None,
        refs: Refs {
            mission: Some(id.into()),
            session: Some(session.into()),
            ..Refs::default()
        },
    };
    content.check()?;

    Ok(content)
}

impl VaporStore {
    /// Context for the person's review. Look up the immutable proposal
    /// before using a notification's mission reference. No notification
    /// fields supplied by an agent can name a brief to include.
    pub fn mission_under_review(
        &self,
        notification: &str,
    ) -> Result<Option<MissionRecord>, String> {
        self.read_missions(|conn| {
            let pending = conn.query_cached(
                "SELECT mission_id,base FROM mission_edits WHERE notification=?1",
                &[notification.into()],
            )?;
            let Some(row) = pending.first() else {
                return Ok(None);
            };
            let mission = get(conn, row.text(0))?;
            Ok((base(&mission)? == row.text(1)).then_some(mission))
        })
    }

    /// An identical retry waits for the same answer. Another session cannot replace it.
    pub fn propose_mission_edit(
        &self,
        host: &str,
        checked: &MissionRecord,
        session: &str,
        edit: &Edit,
        now: Secs,
    ) -> Result<String, String> {
        Self::validate_edit(edit, now)?;
        self.write_missions(|conn| {
            let id = checked.id.as_str();
            let old = get(conn, id)?;
            // The daemon screened both sides of the diff before opening the request.
            if old.title != checked.title || old.brief != checked.brief {
                return Err("The mission changed. Read it again before asking for an edit.".into());
            }
            if old.status == Status::Archived {
                return Err("Reopen the mission before requesting an edit.".into());
            }
            let words = preview(conn, &old, edit)?;
            let base = base(&old)?;
            let input = serde_json::to_string(edit).map_err(|e| e.to_string())?;
            // A rollback can leave a closed or pruned notification behind.
            // Drop only its payload, never apply it or reuse its ID.
            conn.execute_cached(
                "DELETE FROM mission_edits WHERE mission_id=?1 AND NOT EXISTS (
                   SELECT 1 FROM notifications WHERE id=mission_edits.notification AND state<>'resolved'
                 )",
                &[id.into()],
            )?;
            if let Some(row) = conn
                .query_cached(
                    "SELECT notification,session,edit,base FROM mission_edits WHERE mission_id=?1",
                    &[id.into()],
                )?
                .first()
            {
                if row.text(1) == session && row.text(2) == input && row.text(3) == base {
                    return Ok(row.get_string(0));
                }
                return Err("Another edit to this mission is waiting in Needs you.".into());
            }
            let content = permission(id, session, edit, words, now)?;
            let request = notifications::fresh_id()?;
            let writer = format!("session/{session}");
            let w = Write {
                writer: &writer,
                trust: Trust::Declared,
                ..by_vapor(host, now)
            };
            let (_, opened) = notifications::open_in(conn, &w, &request, &key(id), content)?;
            if !opened {
                return Err("An edit is waiting in Needs you.".into());
            }
            conn.execute_cached(
                "INSERT INTO mission_edits(mission_id,notification,session,edit,base,host)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                &[
                    id.into(),
                    request.as_str().into(),
                    session.into(),
                    input.into(),
                    base.into(),
                    host.into(),
                ],
            )?;
            Ok(request)
        })
    }
}

pub(super) fn withdraw(conn: &SqliteConn, id: &str, now: Secs) -> Result<(), String> {
    if let Some(row) = conn
        .query_cached(
            "SELECT host FROM mission_edits WHERE mission_id=?1",
            &[id.into()],
        )?
        .first()
    {
        notifications::clear_in(conn, &by_vapor(row.text(0), now), &key(id))?;
    }
    Ok(())
}

pub(super) fn settle(
    conn: &SqliteConn,
    id: &str,
    row: &NotificationRow,
    end: &Resolution,
    now: Secs,
) -> Result<(), String> {
    let pending = conn.query_cached(
        "DELETE FROM mission_edits WHERE mission_id=?1 AND notification=?2 RETURNING session,edit,base,host",
        &[id.into(),row.id.as_str().into()])?;
    if end.reason != Reason::Answered || end.action.as_deref() != Some("allow_once") {
        return Ok(());
    }
    let pending = pending.first().ok_or("This mission edit has expired.")?;
    let session = pending.text(0);
    let mut edit: Edit = serde_json::from_str(pending.text(1)).map_err(|e| e.to_string())?;
    let old = get(conn, id)?;
    if pending.text(2) != base(&old)? || row.content.refs.session.as_deref() != Some(session) {
        return Err("The mission changed. Reject this edit and request a new one.".into());
    }
    VaporStore::validate_edit(&edit, now)?;
    preview(conn, &old, &edit)?;
    let at = (pending.text(3), now);
    // Only the approved stop policy is a personal decision. The manager uses
    // that distinction to reset its check count. Keep the brief and other
    // edits attributed to the session in the same transaction.
    if let Some(change) = edit.auto_stop.take() {
        let policy = Edit {
            auto_stop: Some(change),
            ..Edit::default()
        };
        VaporStore::edit_in(conn, id, &policy, Author::Person, Some(session), at, None)?;
    }
    if edit.title.is_some()
        || edit.brief.is_some()
        || edit.schedule.is_some()
        || edit.max_workers.is_some()
    {
        VaporStore::edit_in(
            conn,
            id,
            &edit,
            Author::Agent(session.into()),
            Some(session),
            at,
            None,
        )?;
    }
    append(
        conn,
        id,
        &NewEntry {
            author: Author::Person,
            kind: EntryKind::Decision,
            session: Some(session.into()),
            text: format!("Approved one mission edit from session {session}."),
            key: Some(row.id.clone()),
        },
        now,
    )
    .map(drop)
}
