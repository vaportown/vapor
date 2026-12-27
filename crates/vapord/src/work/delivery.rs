// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [work.request] Address the session that owns a task, never a display name.
//! Reserve the wrapper's ordinary idle prompt. Session messages carry no work text.

use super::{
    Actor, DaemonState, Edit, FOLDER, Record, Scope, Subject, TaskState, VaporStore, mission_of,
    project,
};
use vapor_store::work::delivery::{Notice, Recipient};

pub(super) fn recipient(
    scope: &Scope<'_>,
    record: &Record,
    revision: u64,
    edit: &Edit,
) -> Result<Option<Recipient>, String> {
    // A retry after the recipient left must reach the store's retry check.
    if revision != record.revision {
        return Ok(None);
    }
    let session = match edit {
        Edit::Target { reviewer, .. } => reviewer,
        Edit::Transfer {
            to: Subject::Session(id),
        } if matches!(scope.actor, Actor::Person) => id,
        Edit::Review { .. }
        | Edit::Upgrade {
            change:
                vapor_proto::work::UpgradeEdit::Receipt { .. }
                | vapor_proto::work::UpgradeEdit::Inconclusive { .. },
        } => {
            return Ok(match &record.owner {
                Subject::Session(id) => live(scope, record, id),
                Subject::Mission(_) => None,
            });
        }
        _ => return Ok(None),
    };
    live(scope, record, session)
        .map(Some)
        .ok_or_else(|| FOLDER.into())
}

fn live(scope: &Scope<'_>, record: &Record, session: &str) -> Option<Recipient> {
    let task = scope.state.get_task(session)?;
    if task.host_id.as_ref() != Some(scope.state.host_id())
        || !matches!(
            task.state,
            TaskState::Working | TaskState::Waiting | TaskState::Idle
        )
        || project(&task.cwd).as_ref() != Some(&record.project)
    {
        return None;
    }
    Some(Recipient {
        session: session.to_owned(),
        mission: mission_of(&task).map(|(id, _)| id.to_owned()),
        wrapper: task.session_id?.0,
    })
}

/// Match the caller rule for opening work. Only the current, unique local
/// wrapper of this session can claim its notices. No Git reads on empty polls.
pub(crate) fn offers(state: &DaemonState, db: &VaporStore, wrapper: &str) -> Vec<String> {
    let task = state
        .with_tasks(|tasks| {
            let mut live = tasks.records().filter(|t| {
                t.session_id.as_ref().is_some_and(|id| id.0 == wrapper)
                    && t.host_id.as_ref() == Some(state.host_id())
                    && matches!(
                        t.state,
                        TaskState::Working | TaskState::Waiting | TaskState::Idle
                    )
            });
            let t = live.next()?;
            live.next().is_none().then(|| {
                (
                    t.id.clone(),
                    t.cwd.clone(),
                    mission_of(t).map(|(m, _)| m.to_owned()),
                )
            })
        })
        .flatten();
    let Some((session, folder, mission)) = task else {
        return Vec::new();
    };
    db.work_offers(&session, wrapper, mission.as_deref(), || project(&folder))
        .unwrap_or_default()
}

pub(super) fn reports(
    scope: &Scope<'_>,
    record: &Record,
    opening: bool,
) -> Result<Vec<String>, String> {
    if !record.open() {
        return Ok(Vec::new());
    }
    if opening && let Actor::Session(session) = scope.actor {
        scope
            .db
            .work_opened(record, session, DaemonState::now_secs())?;
    }
    if scope.reviewer(record) {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    for receipt in scope.db.work_receipts(record.id)? {
        let label = match receipt.notice {
            Notice::Review => "Review",
            Notice::Transfer => "Transfer",
            Notice::Result if record.upgrade.is_some() => "Work update",
            Notice::Result => "Review result",
        };
        let status = if receipt.opened {
            "Session opened the request."
        } else if scope
            .same_project(&Subject::Session(receipt.session), &record.project, true)
            .is_err()
        {
            if receipt.notice == Notice::Review {
                "Reviewer unavailable. Ask the person to choose another session."
            } else {
                "Session unavailable. Ask the person to transfer this request."
            }
        } else if receipt.sent {
            "Notice sent. Waiting for the session to open the request."
        } else if receipt.queued {
            "Notice queued for an idle prompt."
        } else {
            "Delivery unconfirmed. Ask the session to open the request."
        };
        lines.push(format!("{label} · {status}"));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests;
