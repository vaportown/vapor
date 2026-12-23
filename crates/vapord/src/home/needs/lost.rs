// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One item for the sessions that ended with Rex. A restart of Rex or of the machine ends every
//! session, and nothing brings them back unless the person turned recovery on.
//!
//! A session that is lost gets a mark, the time when its wrapper began, unless the recovery has
//! saved it. The mark goes when there is nothing left to ask: the session is open again, it
//! ended alone, the person closed it or dismissed the item, or its mission brings it back.

use super::{No, actions};
use crate::state::DaemonState;
use crate::{claude_login, rex_link};
use vapor_notify::{AnswerPath, Content, How, Need, Origin, Refs, Request, RequestAction, Urgency};
use vapor_proto::home::Given;
use vapor_proto::missions::mission_of;
use vapor_proto::{LOST_FACET, TaskRecord};
use vapor_providers::rex_recovery::{Recovery, reference};

const KEY: &str = "rex/ended-sessions";
const REOPEN: &str = "approve";
const DISMISS: &str = "dismiss";
/// The mark's name in the session's [`LOST_FACET`].
pub(crate) const BEGAN: &str = "began";
/// When Rex goes down, its sessions may end this many seconds before the link says so.
const ENDING: u64 = 10;

/// The sessions that the item names. Absent when the daemon has yet to compare it with them.
pub(crate) type Named = tokio::sync::Mutex<Option<Vec<String>>>;

#[derive(Debug, PartialEq, Eq)]
enum End {
    WithRex,
    Alone,
    /// The link may be about to say that Rex is gone.
    Unsure,
}

/// How a session ended whose wrapper `began` and was found lost `at` these times. The Rex that
/// runs has `started` before every session in it, and no session outlives its Rex. When both
/// times are the same second, the session came first: hardly any opens as soon as Rex is there.
fn end(began: u64, at: u64, started: u64, now: u64) -> End {
    if began <= started {
        End::WithRex
    } else if now < at + ENDING {
        End::Unsure
    } else {
        End::Alone
    }
}

/// When its wrapper began, and when it was found lost.
fn mark(task: &TaskRecord) -> Option<(u64, u64)> {
    let lost = task.facets.get(LOST_FACET)?;
    Some((lost[BEGAN].as_u64()?, lost["at"].as_u64()?))
}

pub(crate) fn marked(task: &TaskRecord) -> bool {
    mark(task).is_some()
}

/// Takes the mark away, so no item names the session again.
pub(crate) fn forget(task: &mut TaskRecord) {
    if let Some(lost) = task.facets.get_mut(LOST_FACET)
        && let Some(lost) = lost.as_object_mut()
    {
        lost.remove(BEGAN);
    }
}

fn all_marked(state: &DaemonState) -> Vec<TaskRecord> {
    let here = |task: &&TaskRecord| task.host_id.as_ref() == Some(state.host_id()) && marked(task);
    let found = state.with_tasks(|tasks| tasks.records().filter(here).cloned().collect());
    found.unwrap_or_default()
}

/// The sessions to offer. Every other one loses its mark, or waits for the next look. Absent
/// while Rex isn't there.
async fn offered(state: &DaemonState) -> Option<Vec<String>> {
    let started = rex_link::started(state)?;
    let lost = all_marked(state);
    let files = Recovery::new(&state.effective_home_dir());
    let on = move || files.settings().is_some();
    let recovers = !lost.is_empty() && crate::blocking::run(on).await.ok()?;
    let mut offered = Vec::new();
    for task in lost {
        let Some((began, at)) = mark(&task) else {
            continue;
        };
        let reopens = !recovers
            && mission_of(&task).is_none()
            && actions::lost_pane(&task).is_some()
            && actions::conversation(&task).is_some()
            && actions::successor(state, &task).is_none();
        match end(began, at, started, DaemonState::now_secs()) {
            End::WithRex if reopens => offered.push(task.id),
            End::Unsure if reopens => {}
            _ => state.change_session(&task.id, forget).await,
        }
    }
    Some(offered)
}

/// Opens the item, changes its number, or takes it away.
pub(crate) async fn look(state: &DaemonState) {
    // An answer holds this until every session is open.
    let Ok(mut named) = state.ended_with_rex().try_lock() else {
        return;
    };
    let Some(offered) = offered(state).await else {
        return;
    };
    if named.as_ref() == Some(&offered) {
        return;
    }
    let next = (!offered.is_empty()).then(|| content(offered.len()));
    let state = state.clone();
    let write = move || {
        let title = next.as_ref().map(|next| next.title.clone());
        match next {
            Some(next) => claude_login::tell(&state, KEY, next),
            None => claude_login::settle(&state, KEY),
        }
        let there = state
            .vapor_store()
            .ok()?
            .unresolved_notification(KEY)
            .ok()?;
        Some(there.map(|there| there.content.title) == title)
    };
    let saved = crate::blocking::run(write).await.ok().flatten();
    // Otherwise the next look tries again.
    *named = (saved == Some(true)).then_some(offered);
}

fn content(count: usize) -> Content {
    let (title, reopen) = match count {
        1 => ("1 session ended with Rex.".to_owned(), "Reopen it"),
        _ => (format!("{count} sessions ended with Rex."), "Reopen them"),
    };
    let action = |id: &str, label: &str| RequestAction {
        id: id.into(),
        label: label.into(),
        surfaces: Vec::new(),
    };
    Content {
        need: Need::Question,
        origin: Origin {
            how: How::Declared,
            signal: "daemon".into(),
        },
        urgency: Urgency::Active,
        title,
        body: None,
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![action(REOPEN, reopen), action(DISMISS, "Dismiss")],
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }),
        group: None,
        refs: Refs::default(),
    }
}

/// Refuses in words when Rex can't open the sessions, so the item stays.
pub(super) async fn check(state: &DaemonState, key: &str, answer: &Given) -> Result<(), No> {
    match answer {
        Given::One(id) if key == KEY && id == REOPEN => rex_link::ready(state).await,
        _ => Ok(()),
    }
}

/// Carries out the person's answer to the item.
pub(crate) fn answered(state: &DaemonState, key: &str, action: &str) {
    if key != KEY {
        return;
    }
    let (state, reopen) = (state.clone(), action == REOPEN);
    crate::spawn_background(async move {
        let mut last = state.ended_with_rex().lock().await;
        // This makes the next look compare the item with what is left.
        let named = match last.take() {
            Some(named) => Some(named),
            // The daemon has started since the item came.
            None => offered(&state).await,
        };
        for task in all_marked(&state) {
            let other = |named: &Vec<_>| !named.contains(&task.id);
            if named.as_ref().is_some_and(other) {
                continue;
            }
            if reopen && let Some(run) = &task.session_id {
                // The key that the recovery uses for this run. Whoever comes second opens nothing.
                let key = reference(run);
                if let Err(no) = actions::reopen(&state, &task.id, &key, None).await {
                    eprintln!("vapord: session {} didn't open again: {}", task.id, no.1);
                    continue;
                }
            }
            state.change_session(&task.id, forget).await;
        }
    });
}

#[cfg(test)]
#[path = "lost_tests.rs"]
mod tests;
