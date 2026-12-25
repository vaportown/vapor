// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One item for the sessions that ended with Rex. A restart of Rex or of the machine ends every
//! session, and nothing brings them back unless the person turned recovery on.
//!
//! A session that is lost gets a mark, the time when its wrapper began, unless the recovery has
//! saved it. A refusal from Rex marks the session with the reason instead. The mark goes
//! when the session opens, ends alone, or the person closes it or dismisses the item.

use super::{No, actions};
use crate::state::DaemonState;
use crate::{claude_login, rex_link};
use std::collections::{BTreeMap, BTreeSet};
use vapor_notify::{AnswerPath, Content, How, Need, Origin, Refs, Request, RequestAction, Urgency};
use vapor_proto::home::Given;
use vapor_proto::missions::mission_of;
use vapor_proto::{LOST_FACET, SessionId, TaskRecord, TaskState};
use vapor_providers::rex_recovery::{Recovery, reference};

const KEY: &str = "rex/ended-sessions";
const REOPEN: &str = "approve";
const DISMISS: &str = "dismiss";
/// The mark's name in the session's [`LOST_FACET`].
pub(crate) const BEGAN: &str = "began";
/// When Rex goes down, its sessions may end this many seconds before the link says so.
const ENDING: u64 = 10;

/// A refusal proves the run still needs a pane, even if Rex itself never restarted.
const REASON: &str = "reason";
pub(crate) const RETRY: &str = "vapor.reopen_if_refused";

/// Keep the original run until the new wrapper registers, even across daemon restarts.
#[derive(serde::Serialize, serde::Deserialize)]
struct Retry {
    session: SessionId,
    block: String,
    window: Option<String>,
    lost: serde_json::Map<String, serde_json::Value>,
}

pub(crate) fn remember(task: &TaskRecord, next: &mut TaskRecord) {
    next.facets.remove(RETRY);
    if mission_of(task).is_none()
        && (marked(task) || pending(task))
        && let Some(lost) = task.facets.get(LOST_FACET).and_then(|f| f.as_object())
        && let Some(block) = actions::lost_pane(task)
        && let Some(session) = &task.session_id
    {
        let retry = Retry {
            session: session.clone(),
            block: block.into(),
            window: task.rex_window.clone(),
            lost: lost.clone(),
        };
        next.facets.insert(RETRY.into(), serde_json::json!(retry));
    }
}

pub(crate) fn pending(task: &TaskRecord) -> bool {
    task.state == TaskState::Failed
        && task
            .facets
            .get(LOST_FACET)
            .is_some_and(|f| f["rex_recovery"] == true)
}

pub(crate) fn refused(task: &mut TaskRecord, reason: &str) -> bool {
    let Some(saved) = task.facets.remove(RETRY) else {
        return false;
    };
    let Ok(retry) = serde_json::from_value::<Retry>(saved) else {
        return false;
    };
    task.facets.insert(LOST_FACET.into(), retry.lost.into());
    offer_instead(task, reason);
    task.session_id = Some(retry.session);
    task.rex_block = Some(retry.block);
    task.rex_window = retry.window;
    true
}

pub(crate) fn offer_instead(task: &mut TaskRecord, reason: &str) {
    if let Some(lost) = task
        .facets
        .get_mut(LOST_FACET)
        .and_then(|v| v.as_object_mut())
    {
        lost.remove("rex_recovery");
        lost.insert(REASON.into(), reason.into());
    }
}

#[derive(PartialEq, Eq)]
struct Offer {
    id: String,
    reason: String,
    interrupted: bool,
}

/// Keep a missing folder out of the session record. The person can put it back and retry
/// with the original checkpoint.
#[derive(Default)]
pub(crate) struct Item {
    named: Option<BTreeMap<SessionId, Offer>>,
    waiting: BTreeMap<SessionId, String>,
    describe: BTreeSet<String>,
}

pub(crate) type Named = tokio::sync::Mutex<Option<Item>>;

impl Item {
    /// The queue appends the interruption count to a one-line offer. With a
    /// reason, the item includes that count separately so the advice stays intact.
    pub(super) fn contains(&self, id: &str) -> bool {
        self.describe.contains(id)
    }

    pub(crate) fn waiting(&self, task: &TaskRecord) -> bool {
        task.session_id
            .as_ref()
            .is_some_and(|id| self.waiting.contains_key(id))
            && pending(task)
    }

    pub(crate) fn wait(&mut self, run: SessionId, reason: String) {
        self.waiting.insert(run, reason);
    }
}

pub(crate) fn folder(state: &DaemonState, cwd: &str) -> Result<(), No> {
    actions::exists(cwd).map(|_| ()).map_err(|mut no| {
        if let Ok(path) = std::path::Path::new(cwd).strip_prefix(state.effective_home_dir()) {
            no.1 = format!("There is no folder ~/{}.", path.display());
        }
        no
    })
}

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
    mark(task).is_some() || reason(task).is_some()
}

fn reason(task: &TaskRecord) -> Option<&str> {
    task.facets.get(LOST_FACET)?[REASON].as_str()
}

/// Takes the mark away, so no item names the session again.
pub(crate) fn forget(task: &mut TaskRecord) {
    if let Some(lost) = task.facets.get_mut(LOST_FACET)
        && let Some(lost) = lost.as_object_mut()
    {
        lost.remove(BEGAN);
        lost.remove(REASON);
        lost.remove("rex_recovery");
    }
}

async fn forget_run(state: &DaemonState, task: &TaskRecord) {
    state
        .change_session(&task.id, |current| {
            if current.session_id == task.session_id {
                forget(current);
            }
        })
        .await;
}

fn all_marked(state: &DaemonState, item: &Item) -> Vec<TaskRecord> {
    let here = |task: &&TaskRecord| {
        task.host_id.as_ref() == Some(state.host_id()) && (marked(task) || item.waiting(task))
    };
    let found = state.with_tasks(|tasks| tasks.records().filter(here).cloned().collect());
    found.unwrap_or_default()
}

/// The sessions to offer. Every other one loses its mark, or waits for the next look. Absent
/// while Rex isn't there.
async fn offered(state: &DaemonState, item: &mut Item) -> Option<BTreeMap<SessionId, Offer>> {
    let started = rex_link::started(state)?;
    let lost = all_marked(state, item);
    let files = Recovery::new(&state.effective_home_dir());
    let on = move || files.settings().is_some();
    let recovers = !lost.is_empty() && crate::blocking::run(on).await.ok()?;
    let mut offered = BTreeMap::new();
    for task in lost {
        let Some(run) = &task.session_id else {
            continue;
        };
        let failure = item
            .waiting
            .get(run)
            .map(String::as_str)
            .or_else(|| reason(&task));
        let reopens = (failure.is_some() || !recovers)
            && mission_of(&task).is_none()
            && actions::lost_pane(&task).is_some()
            && actions::conversation(&task).is_some()
            && actions::successor(state, &task).is_none();
        let ended = mark(&task).map(|(began, at)| end(began, at, started, DaemonState::now_secs()));
        if reopens && (failure.is_some() || ended == Some(End::WithRex)) {
            offered.insert(
                run.clone(),
                Offer {
                    id: task.id.clone(),
                    reason: failure.unwrap_or_default().to_owned(),
                    interrupted: crate::tasks::cut_off(&task),
                },
            );
        } else if !reopens || ended != Some(End::Unsure) {
            forget_run(state, &task).await;
        }
    }
    item.waiting.retain(|run, _| offered.contains_key(run));
    Some(offered)
}

/// Opens the item, changes its number, or takes it away.
pub(crate) async fn look(state: &DaemonState) {
    // An answer holds this until every session is open.
    let Ok(mut guard) = state.ended_with_rex().try_lock() else {
        return;
    };
    // Before the first layout, the queue still counts the marks saved on disk.
    let mut initial = Item::default();
    let Some(offered) = offered(state, guard.as_mut().unwrap_or(&mut initial)).await else {
        return;
    };
    let item = guard.get_or_insert(initial);
    if item.named.as_ref() == Some(&offered) {
        return;
    }
    item.describe.clear();
    let next = (!offered.is_empty()).then(|| {
        let mut next = content(offered.len());
        let reasons: BTreeSet<_> = offered
            .values()
            .map(|offer| offer.reason.as_str())
            .filter(|why| !why.is_empty())
            .collect();
        if reasons.is_empty() {
            item.describe
                .extend(offered.values().map(|offer| offer.id.clone()));
        } else {
            let mut words = reasons.into_iter().collect::<Vec<_>>().join("\n");
            match offered.values().filter(|offer| offer.interrupted).count() {
                0 => {}
                1 => words.push_str("\nRex interrupted work in 1 session."),
                n => words.push_str(&format!("\nRex interrupted work in {n} sessions.")),
            }
            next.body = Some(
                words
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .take(vapor_notify::record::MAX_BODY)
                    .collect(),
            );
        }
        next
    });
    let state = state.clone();
    let write = move || {
        let expected = next.clone();
        match next {
            Some(next) => claude_login::tell(&state, KEY, next),
            None => claude_login::settle(&state, KEY),
        }
        let there = state
            .vapor_store()
            .ok()?
            .unresolved_notification(KEY)
            .ok()?;
        Some(there.map(|there| there.content) == expected)
    };
    let saved = crate::blocking::run(write).await.ok().flatten();
    // Otherwise the next look tries again.
    item.named = (saved == Some(true)).then_some(offered);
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
        let mut guard = state.ended_with_rex().lock().await;
        let last = guard.get_or_insert_default();
        // This makes the next look compare the item with what is left.
        let named = match last.named.take() {
            Some(named) => Some(named),
            // The daemon has started since the item came.
            None => offered(&state, last).await,
        };
        for task in all_marked(&state, last) {
            let Some(run) = &task.session_id else {
                continue;
            };
            if named.as_ref().is_some_and(|list| !list.contains_key(run)) {
                continue;
            }
            let waited = last.waiting.remove(run).is_some();
            if reopen {
                // Share the first key with recovery. After a failed start Rex may
                // still know that key and return a pane whose wrapper is fenced.
                // A retry after a missing folder is also the person's own opening.
                let key = if waited || reason(&task).is_some() {
                    rex_link::random()
                } else {
                    reference(run)
                };
                if let Err(no) = actions::reopen(&state, &task.id, &key, None).await {
                    last.wait(run.clone(), no.1);
                    continue;
                }
            }
            forget_run(&state, &task).await;
        }
    });
}

#[cfg(test)]
#[path = "lost_tests.rs"]
mod tests;
