// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [work.request] An assignment and its inbox line commit together. A wrapper
//! sending the line and a session opening the request are separate observations.

use super::{Edit, Record, SqliteConn, Subject, VaporStore};
use crate::landings::InboxRow;
use vapor_proto::work::{UpgradeEdit, UpgradePhase};

pub struct Recipient {
    pub session: String,
    pub wrapper: String,
    pub mission: Option<String>,
}

pub struct Receipt {
    pub notice: Notice,
    pub session: String,
    pub opened: bool,
    pub sent: bool,
    pub queued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Review,
    Transfer,
    Result,
}

impl Notice {
    fn kind(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Transfer => "transfer",
            Self::Result => "result",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "review" => Some(Self::Review),
            "transfer" => Some(Self::Transfer),
            "result" => Some(Self::Result),
            _ => None,
        }
    }

    /// Never quote the finding, title, or next step in the prompt.
    pub fn line(self, id: u64) -> String {
        let (what, item) = match self {
            Self::Review => ("was assigned to this session for review", "assignment"),
            Self::Transfer => ("was transferred to this session", "assignment"),
            Self::Result => ("has a review", "result"),
        };
        format!(
            "Work request #{id} {what}. Read vapor work show {id} for the current {item}. This notice grants no permission."
        )
    }

    fn current_line(self, work: &Record) -> String {
        if self == Self::Result && work.upgrade.is_some() {
            let id = work.id;
            format!(
                "Work request #{id} has an update. Read vapor work show {id} for the current result. This notice grants no permission."
            )
        } else {
            self.line(work.id)
        }
    }

    fn addressed_to(self, record: &Record, session: &str) -> bool {
        let owner = matches!(&record.owner, Subject::Session(id) if id == session);
        match self {
            Self::Review => record
                .target
                .as_ref()
                .is_some_and(|t| t.reviewer == session && t.review.is_none()),
            Self::Transfer => owner,
            Self::Result => {
                owner
                    && (record.target.as_ref().is_some_and(|t| t.review.is_some())
                        || record.upgrade.as_ref().is_some_and(|u| {
                            matches!(
                                u.phase,
                                UpgradePhase::Inconclusive | UpgradePhase::Settled(_)
                            )
                        }))
            }
        }
    }
}

pub(super) fn record(
    conn: &SqliteConn,
    work: &Record,
    edit: &Edit,
    recipient: Option<&Recipient>,
    at: u64,
) -> Result<(), String> {
    let kind = match edit {
        Edit::Target { .. } | Edit::Review { .. } => "review",
        Edit::Upgrade {
            change: UpgradeEdit::Receipt { .. } | UpgradeEdit::Inconclusive { .. },
        } => "result",
        Edit::Transfer { .. } => "transfer",
        Edit::Finish { .. } | Edit::Cancel => "both",
        _ => return Ok(()),
    };
    // Retire both a waiting notice and one an old wrapper might fail to
    // settle. A claim already in flight carries no executable instruction.
    conn.execute_cached(
        "UPDATE session_inbox SET state='failed',outcome='stale',settled_at=?3
         WHERE id IN (SELECT message FROM work_delivery WHERE work=?1 AND (kind IN (?2,'result') OR ?2='both'))
           AND source='mission' AND state IN ('queued','claimed')",
        &[work.id.into(), kind.into(), at.into()],
    )?;
    conn.execute_cached(
        "DELETE FROM work_delivery WHERE work=?1 AND (kind IN (?2,'result') OR ?2='both')",
        &[work.id.into(), kind.into()],
    )?;
    if kind == "result" || matches!(edit, Edit::Review { .. }) {
        // An unavailable inbox or mission must not veto the review. Roll back
        // the notice and its receipt together, keeping the verdict above.
        conn.exec_batch("SAVEPOINT review_notice")?;
        let result = match (&work.owner, recipient) {
            (Subject::Mission(id), _) if kind == "result" => crate::missions::work_message(
                conn,
                id,
                format!(
                    "Work {} has an upgrade result. Ask a worker to read vapor work show {}. This notice grants no permission.",
                    work.id, work.id
                ),
                at,
            ),
            (Subject::Mission(id), _) => crate::missions::work_reviewed(conn, id, work.id, at),
            (Subject::Session(_), Some(to)) => queue(conn, work, Notice::Result, to, at),
            _ => Ok(()),
        };
        if result.is_err() {
            conn.exec_batch("ROLLBACK TO review_notice")?;
        }
        return conn.exec_batch("RELEASE review_notice");
    }
    let Some(recipient) = recipient else {
        return Ok(());
    };
    let notice = match edit {
        Edit::Target { reviewer, .. } if reviewer == &recipient.session => Notice::Review,
        Edit::Transfer {
            to: Subject::Session(id),
        } if id == &recipient.session => Notice::Transfer,
        _ => return Err("Read the assignment again before sending it.".into()),
    };
    queue(conn, work, notice, recipient, at)
}

fn queue(
    conn: &SqliteConn,
    work: &Record,
    notice: Notice,
    recipient: &Recipient,
    at: u64,
) -> Result<(), String> {
    let session = recipient.session.as_str();
    if !notice.addressed_to(work, session) || recipient.wrapper.is_empty() {
        return Err("Read the assignment again before sending it.".into());
    }
    // A transfer that has not left the inbox sends the new owner to the
    // same request. Avoid starting a second turn for the same read.
    if notice == Notice::Result
        && !conn
            .query_cached(
                "SELECT 1 FROM work_delivery d JOIN session_inbox i ON i.id=d.message
         WHERE d.work=?1 AND d.kind='transfer' AND d.session=?2 AND d.mission IS ?3
         AND d.opened IS NULL AND i.state='queued' AND i.claimed_at IS NULL",
                &[
                    work.id.into(),
                    session.into(),
                    recipient.mission.clone().into(),
                ],
            )?
            .is_empty()
    {
        return Ok(());
    }
    let message = format!("work/{}/{}", work.id, work.revision);
    conn.execute_cached(
        "INSERT INTO work_delivery(work,kind,message,session,mission) VALUES(?1,?2,?3,?4,?5)",
        &[
            work.id.into(),
            notice.kind().into(),
            message.as_str().into(),
            session.into(),
            recipient.mission.clone().into(),
        ],
    )?;
    // The mission source keeps a downgraded daemon from typing a work/
    // key. The current inbox decoder recovers the sender from this pair.
    conn.execute_cached(
        "INSERT INTO session_inbox(id,session,wrapper_session,text,source,state,created)
         VALUES(?1,?2,?3,?4,'mission','queued',?5)",
        &[
            message.as_str().into(),
            session.into(),
            recipient.wrapper.as_str().into(),
            notice.current_line(work).into(),
            at.into(),
        ],
    )?;
    Ok(())
}

// Recheck inside the claim transaction. A paused mission can resume. A
// stale or unreadable assignment cannot wake a session.
pub(crate) fn may_tell(conn: &SqliteConn, row: &InboxRow, now: u64) -> Result<bool, String> {
    let rows = conn.query_cached(
        "SELECT d.mission,w.state,d.kind FROM work_delivery d
         JOIN work_records w ON w.id=d.work
         WHERE d.message=?1 AND d.session=?2 AND d.opened IS NULL AND w.open=1",
        &[row.id.as_str().into(), row.session.as_str().into()],
    )?;
    let Some(r) = rows.first() else {
        return Ok(false);
    };
    let Ok(record) = r.json::<Record>(1) else {
        return Ok(false);
    };
    let Some(notice) = Notice::parse(r.text(2)) else {
        return Ok(false);
    };
    if !notice.addressed_to(&record, &row.session)
        || !record.open()
        || record.hold.is_some()
        // An upgrade proposal can arrive after a review has already
        // queued the original, more specific review message.
        || (row.text != notice.current_line(&record)
            && !(notice == Notice::Result
                && record.target.as_ref().is_some_and(|t|t.review.is_some())
                && row.text == notice.line(record.id)))
    {
        return Ok(false);
    }
    let owner = match &record.owner {
        Subject::Mission(id) => Some(id.as_str()),
        Subject::Session(_) => None,
    };
    for id in [r.get_opt_string(0).as_deref(), owner]
        .into_iter()
        .flatten()
    {
        if !mission_ready(conn, id, now)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// [missions.stop] A delayed scheduler must not extend a mission's
/// operating window for deliveries or upgrade starts.
pub(super) fn mission_ready(conn: &SqliteConn, id: &str, now: u64) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM missions WHERE id=?1 AND status='active' AND done=0
             AND NOT EXISTS (SELECT 1 FROM mission_auto_stop WHERE mission_id=?1 AND until_secs<=?2)
             AND CASE WHEN json_valid(manager) THEN
                 json_type(manager,'$.limit.full') IS NOT 'object'
                 AND json_type(manager,'$.pace.waiting') IS NOT 'true'
                 AND json_type(manager,'$.plan.notify_only') IS NOT 'true'
                 AND coalesce(json_extract(manager,'$.plan.report_at') > ?2, 1)
                 AND (json_extract(manager,'$.plan.github_run') IS NULL OR json_extract(manager,'$.wake.observed_at') IS NOT NULL)
               ELSE 0 END
             AND NOT EXISTS (SELECT 1 FROM mission_read_failures WHERE mission_id=?1)",
            &[id.into(), now.into()],
        )?
        .is_empty())
}

impl VaporStore {
    /// A show request records the exact session's first read of the current
    /// assignment. Neither retries nor reads of superseded work advance it.
    pub fn work_opened(&self, record: &Record, session: &str, at: u64) -> Result<(), String> {
        // Most shows have nothing to acknowledge. Only take the writer for
        // a current unread receipt, then recheck the revision in the update.
        let unread = self.read(|conn| {
            conn.query_cached(
                "SELECT 1 FROM work_delivery d JOIN work_records w ON w.id=d.work
                 WHERE d.work=?1 AND d.session=?2 AND d.opened IS NULL
                   AND w.open=1 AND json_extract(w.state,'$.revision')=?3 LIMIT 1",
                &[record.id.into(), session.into(), record.revision.into()],
            )
        })?;
        if unread.is_empty() {
            return Ok(());
        }
        self.write_tx(|conn| {
            let changed = conn.execute_cached(
                "UPDATE work_delivery SET opened=?4 WHERE work=?1 AND session=?2 AND opened IS NULL
                 AND EXISTS (SELECT 1 FROM work_records WHERE id=?1 AND open=1 AND json_extract(state,'$.revision')=?3)",
                &[record.id.into(),session.into(),record.revision.into(),at.into()],
            )?;
            if changed != 0 {
                conn.execute_cached(
                    "UPDATE session_inbox SET state='failed',outcome='opened',settled_at=?3
                     WHERE id IN (SELECT message FROM work_delivery WHERE work=?1 AND session=?2)
                     AND source='mission' AND state='queued'",
                    &[record.id.into(), session.into(), at.into()],
                )?;
            }
            Ok(())
        })
    }

    pub fn work_receipts(&self, id: u64) -> Result<Vec<Receipt>, String> {
        let rows = self.read(|conn| {
            conn.query_cached(
                "SELECT d.kind, d.session, d.opened IS NOT NULL, i.state, i.claimed_at IS NULL
                 FROM work_delivery d LEFT JOIN session_inbox i ON i.id=d.message
                 WHERE d.work=?1 ORDER BY d.kind",
                &[id.into()],
            )
        })?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(Receipt {
                    notice: Notice::parse(r.text(0))?,
                    session: r.get_string(1),
                    opened: r.get_i64(2) != 0,
                    sent: r.text(3) == "delivered",
                    queued: r.text(3) == "queued" && r.get_i64(4) != 0,
                })
            })
            .collect())
    }

    /// Most polls have no work waiting. Avoid scanning the session list
    /// or opening a project in that case.
    pub fn work_waiting(&self) -> Result<bool, String> {
        self.read(|conn| {
            conn.query_cached(
                "SELECT 1 FROM work_delivery d JOIN session_inbox i ON i.id=d.message
                 WHERE d.opened IS NULL AND i.state IN ('queued','claimed') LIMIT 1",
                &[],
            )
            .map(|rows| !rows.is_empty())
        })
    }

    /// The daemon authenticates one live task before fetching these messages.
    /// A change of wrapper can move a notice that was never offered. Moving
    /// an uncertain claim to a different wrapper could type the line twice.
    pub fn work_offers(
        &self,
        session: &str,
        wrapper: &str,
        mission: Option<&str>,
        project: impl FnOnce() -> Option<String>,
    ) -> Result<Vec<String>, String> {
        let rows = self.read(|conn| {
            conn.query_cached(
                "SELECT d.message, json_extract(w.state,'$.project'), i.wrapper_session, i.claimed_at IS NULL
                 FROM work_delivery d JOIN work_records w ON w.id=d.work
                 JOIN session_inbox i ON i.id=d.message
                 WHERE d.session=?1 AND d.mission IS ?2 AND d.opened IS NULL AND w.open=1
                   AND i.source='mission' AND i.state IN ('queued','claimed')",
                &[session.into(), mission.map(str::to_owned).into()],
            )
        })?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let Some(project) = project() else {
            return Ok(Vec::new());
        };
        let mut ids = Vec::new();
        let mut moves = Vec::new();
        for row in rows {
            if row.text(1) != project {
                continue;
            }
            if row.text(2) == wrapper {
                ids.push(row.get_string(0));
            } else if row.get_i64(3) != 0 {
                moves.push(row);
            }
        }
        if !moves.is_empty() {
            self.write_tx(|conn| {
                for row in moves {
                    if conn.execute_cached(
                        "UPDATE session_inbox SET wrapper_session=?2 WHERE id=?1 AND wrapper_session=?3
                         AND source='mission' AND state='queued' AND claimed_at IS NULL",
                        &[row.text(0).into(), wrapper.into(), row.text(2).into()],
                    )? != 0 {
                        ids.push(row.get_string(0));
                    }
                }
                Ok(())
            })?;
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests;
