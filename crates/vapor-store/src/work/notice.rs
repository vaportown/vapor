// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Review prompts never contain an agent-supplied command or a key.
//! Dismissing the notice leaves every decision with the person.

use super::{Edit, Record, SqliteConn, Subject, UpgradeEdit};
use crate::notifications::{self, Write};
use vapor_events::{Timestamp, Trust};
use vapor_notify::{AnswerPath, Content, How, Need, Origin, Refs, Request, RequestAction, Urgency};
use vapor_proto::work::UpgradePhase;

fn event(host: &str, now: u64) -> Write<'_> {
    Write {
        host,
        request_id: None,
        writer: "",
        trust: Trust::Internal,
        now: Timestamp::from_secs(now),
    }
}

/// Called after the Work edit inside its transaction. A stale retry never
/// reaches this point. Progress updates cannot revive a dismissed notice.
pub(super) fn changed(
    conn: &SqliteConn,
    host: &str,
    record: &Record,
    edit: &Edit,
    now: u64,
) -> Result<(), String> {
    let Some(upgrade) = &record.upgrade else {
        return Ok(());
    };
    let id = record.id;
    let key = format!("work/upgrade/{id}");
    let w = event(host, now);
    if !record.open() || upgrade.phase != UpgradePhase::Proposed {
        return notifications::clear_in(conn, &w, &key);
    }
    if !matches!(
        edit,
        Edit::Upgrade {
            change: UpgradeEdit::Propose { .. }
        }
    ) {
        return Ok(());
    }
    let content = Content {
        need: Need::Review,
        origin: Origin {
            how: How::Declared,
            signal: "daemon".into(),
        },
        urgency: Urgency::Active,
        title: format!("Review the upgrade test for request {id}."),
        body: Some(format!(
            "Run `vapor work show {id}` in your terminal. Verify the runner’s public key independently before you authorize a start. Dismiss hides this reminder."
        )),
        detail: None,
        request: Some(Request {
            answer: None,
            answer_path: AnswerPath::Mailbox,
            expires: None,
            actions: vec![RequestAction {
                id: "dismiss".into(),
                label: "Dismiss".into(),
                surfaces: Vec::new(),
            }],
        }),
        group: None,
        // A pending request can outlive the originating session.
        refs: Refs {
            mission: match &record.owner {
                Subject::Mission(id) => Some(id.clone()),
                Subject::Session(_) => None,
            },
            ..Refs::default()
        },
    };
    content.check()?;
    notifications::open_in(conn, &w, &notifications::fresh_id()?, &key, content).map(drop)
}

/// The mission status and brief trigger revokes unclaimed upgrades in SQL.
/// Retire the corresponding reminders through the notification lifecycle.
pub(crate) fn withdraw(
    conn: &SqliteConn,
    host: &str,
    mission: &str,
    now: u64,
) -> Result<(), String> {
    for row in conn.query_cached(
        "SELECT key FROM notifications WHERE state<>'resolved'
         AND mission=?1 AND key GLOB 'work/upgrade/*'",
        &[mission.into()],
    )? {
        notifications::clear_in(conn, &event(host, now), row.text(0))?;
    }
    Ok(())
}
