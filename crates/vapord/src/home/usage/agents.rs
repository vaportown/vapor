// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Working agents on this machine. A lease stays open at an idle prompt, and
//! one lease may cover many agents. None of these counts controls a lease.

use super::{DaemonState, lock};
use crate::home::{sessions, touch};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use vapor_core::usage_outlook::{AgentMinutes, RECENT};
use vapor_proto::home::{Login, Secs, Session, SessionState};
use vapor_proto::{AccountId, AccountRecord, NATIVE_SESSION_FACET, TaskRecord, TaskState};
use vapor_providers::used::Agent;

/// After three missed half-minute scans the last list can no longer tell
/// who is working. A single helper can also go silent without a final notice.
const LATE: Secs = 90;
const SILENT: Secs = 15 * 60;
const MINUTES: usize = RECENT as usize / 60;

type Counts = BTreeMap<String, u32>;
/// Login, native conversation, and the last sighting of each active helper.
type Helpers = BTreeMap<AccountId, BTreeMap<String, Vec<Secs>>>;

#[derive(Debug, Default)]
pub(super) struct Activity {
    managers: Counts,
    helpers: Helpers,
    seen: Option<Secs>,
    sampled: Option<Secs>,
    samples: BTreeMap<AccountId, VecDeque<u32>>,
    minutes: BTreeMap<AccountId, AgentMinutes>,
}

impl Activity {
    fn fresh(at: Option<Secs>, now: Secs) -> bool {
        at.is_some_and(|at| at <= now && now - at <= LATE)
    }

    pub(super) fn history(&self, now: Secs) -> BTreeMap<AccountId, AgentMinutes> {
        if Self::fresh(self.sampled, now) {
            self.minutes.clone()
        } else {
            BTreeMap::new()
        }
    }

    /// Take one reading a minute, even when nobody has Home open. A gap or
    /// restart loses the series. An observed zero is different from a gap.
    fn sample(
        &mut self,
        now: Secs,
        logins: &[AccountRecord],
        counts: &Counts,
        missing: &BTreeSet<AccountId>,
    ) {
        let before = self.sampled.replace(now);
        if before.is_none_or(|at| at / 60 + 1 != now / 60) {
            self.samples.clear();
        }
        self.minutes.clear();
        self.samples
            .retain(|id, _| logins.iter().any(|row| row.id == *id));
        for login in logins {
            if missing.contains(&login.id) {
                self.samples.remove(&login.id);
                continue;
            }
            let samples = self.samples.entry(login.id.clone()).or_default();
            if samples.len() == MINUTES {
                samples.pop_front();
            }
            samples.push_back(*counts.get(&login.id.0).unwrap_or(&0));
            if samples.len() == MINUTES {
                let mut newest = samples.iter().rev().copied().map(u64::from);
                let last_hour = newest.by_ref().take(60).sum();
                let previous_two = newest.sum();
                self.minutes.insert(
                    login.id.clone(),
                    AgentMinutes {
                        last_hour,
                        previous_two,
                    },
                );
            }
        }
    }
}

/// [usage.login] Finish and start records can come from different files in
/// either order. On a tie the finish wins.
pub(in crate::home) fn observe<'a>(
    state: &DaemonState,
    now: Secs,
    logins: &[AccountRecord],
    records: impl IntoIterator<Item = (&'a AccountId, &'a str, Agent, bool)>,
) {
    let mut latest = BTreeMap::new();
    let mut unread = BTreeSet::new();
    for (login, root, agent, current) in records {
        let at = agent.at_ms / 1_000;
        if at > now || now - at >= SILENT {
            continue;
        }
        let key = (login, root, agent.id);
        if !current && agent.running {
            unread.insert((login, root));
        }
        let note = (agent.at_ms, !agent.running || !current);
        let best = latest.entry(key).or_insert(note);
        *best = (*best).max(note);
    }
    let mut helpers = Helpers::new();
    for ((login, root, _), (at, ended)) in latest {
        if !ended {
            helpers
                .entry(login.clone())
                .or_default()
                .entry(root.into())
                .or_default()
                .push(at / 1_000);
        }
    }
    let notes = &state.usage_notes().agents;
    let mut activity = lock(notes);
    let changed = activity.helpers != helpers;
    activity.seen = Some(now);
    activity.helpers = helpers;
    let due = activity
        .sampled
        .is_none_or(|at| at > now || at / 60 != now / 60);
    let sample = due.then(|| (activity.managers.clone(), activity.helpers.clone()));
    drop(activity);
    if changed {
        touch(state);
    }
    let Some((mut counts, mut live)) = sample else {
        return;
    };
    // A failed queue read gives no sample. Reading the queue also checks
    // task records, so it must happen before taking the task lock below.
    let Some(waiting) = crate::home::needs::waiting_sessions(state) else {
        return;
    };
    let mut missing = BTreeSet::new();
    let Some(()) = state.with_tasks(|tasks| {
        for task in tasks.records() {
            if matches!(task.state, TaskState::Exited | TaskState::Failed)
                || !sessions::is_here(state, task)
                || task.uses_connection()
            {
                continue;
            }
            let Some(login) = &task.account_id else {
                continue;
            };
            let status = sessions::state_of(task);
            if status == SessionState::Working && !waiting.contains(&task.id) {
                *counts.entry(login.0.clone()).or_default() += 1;
            }
            if status != SessionState::Closed {
                if !unread.is_empty()
                    && let Some(root) = native_root(task, login)
                    && unread.contains(&(login, root))
                {
                    missing.insert(login.clone());
                }
                add_helpers(&mut counts, &mut live, task, now);
            }
        }
    }) else {
        return;
    };
    lock(notes).sample(now, logins, &counts, &missing);
}

fn native_root<'a>(task: &'a TaskRecord, login: &AccountId) -> Option<&'a str> {
    let native = task.facets.get(NATIVE_SESSION_FACET)?;
    if native["provider"]
        .as_str()
        .is_some_and(|s| s != task.provider.as_str())
        || native["account_id"].as_str().is_some_and(|s| s != login.0)
    {
        return None;
    }
    native["id"].as_str()
}

/// A rotated login can keep a copy of the same conversation. Only the
/// current one can claim its helpers, and only once.
fn add_helpers(counts: &mut Counts, helpers: &mut Helpers, task: &TaskRecord, now: Secs) {
    let Some(login) = &task.account_id else {
        return;
    };
    let Some(roots) = helpers.get_mut(login) else {
        return;
    };
    let Some(helpers) = native_root(task, login).and_then(|id| roots.remove(id)) else {
        return;
    };
    let since = crate::tasks::helpers_since(task);
    for seen in helpers {
        if seen >= since && now.saturating_sub(seen) < SILENT {
            *counts.entry(login.0.clone()).or_default() += 1;
        }
    }
}

/// The screen already knows which leads are waiting for an answer. Use that
/// list even if the login readings are cached.
pub(super) fn show(state: &DaemonState, now: Secs, sessions: &[Session], logins: &mut [Login]) {
    let activity = lock(&state.usage_notes().agents);
    let mut counts = activity.managers.clone();
    let mut helpers = if Activity::fresh(activity.seen, now) {
        activity.helpers.clone()
    } else {
        Helpers::new()
    };
    drop(activity);
    for session in sessions {
        if session.state == SessionState::Working
            && let Some(login) = &session.login
        {
            *counts.entry(login.clone()).or_default() += 1;
        }
    }
    if !helpers.is_empty() {
        state.with_tasks(|tasks| {
            for session in sessions {
                if session.state != SessionState::Closed
                    && !session.finished()
                    && let Some(task) = tasks.by_id(&session.id)
                    && !task.uses_connection()
                    && task.account_id.as_ref().map(|id| &id.0) == session.login.as_ref()
                {
                    add_helpers(&mut counts, &mut helpers, task, now);
                }
            }
        });
    }
    for login in logins {
        login.agents = Some(*counts.get(&login.id).unwrap_or(&0));
    }
}

/// The manager has no session. Count it only during an actual call, also
/// dropping it on a stop, a client error or a panic.
pub(crate) fn manager_agent<'a>(state: &'a DaemonState, login: &'a AccountId) -> impl Drop + 'a {
    struct Manager<'a>(&'a DaemonState, &'a AccountId);
    impl Drop for Manager<'_> {
        fn drop(&mut self) {
            let mut activity = lock(&self.0.usage_notes().agents);
            if let Some(n) = activity.managers.get_mut(&self.1.0) {
                *n -= 1;
                if *n == 0 {
                    activity.managers.remove(&self.1.0);
                }
            }
            drop(activity);
            touch(self.0);
        }
    }
    *lock(&state.usage_notes().agents)
        .managers
        .entry(login.0.clone())
        .or_default() += 1;
    touch(state);
    Manager(state, login)
}

#[cfg(test)]
#[path = "agents_tests.rs"]
mod tests;
