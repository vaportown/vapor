// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What happens to a session itself: it moves to another login, its client shortens the
//! conversation, or Vapor opens it again.

use crate::{state::DaemonState, tasks::REOPENING};
use vapor_proto::home::{Changing, Live, Secs};
use vapor_proto::{AccountId, LiveActivity, RESUME_FACET, SessionId, TaskRecord, TaskState};
use vapor_providers::recent::Doing;

/// No move and no start takes longer. What nobody ended says nothing any more after this.
const LONGEST: Secs = 120;

#[derive(Debug, Clone, PartialEq)]
pub(in crate::home) struct Change {
    pub(super) what: Changing,
    pub(super) since: Secs,
}

/// What one session goes through.
#[derive(Default)]
pub(in crate::home) struct Changes(Option<Change>);

impl Changes {
    pub(in crate::home) fn read(&mut self, state: &DaemonState, session: &str) -> Option<Change> {
        let before = self.0.take();
        let task = state.with_tasks(|tasks| {
            let task = tasks.by_id(session)?;
            let what = noted(task, before.as_ref().map(|change| &change.what));
            let noted = what.map(|what| Change {
                what,
                since: task.updated_at_secs,
            });
            Some((noted, task.session_id.clone(), task.account_id.clone()))
        });
        let (noted, wrapper, login) = task.flatten()?;
        let mut change = match noted {
            Some(change) => change,
            // The lock of the sessions is free again. Nobody may hold it and wait for this one.
            None => moves(state, &wrapper?, &login?)?,
        };
        // It is still the same one, whatever was written about the session meanwhile.
        if let Some(before) = before.filter(|before| before.what == change.what) {
            change.since = before.since;
        }
        self.0 = Some(change);
        self.0.clone()
    }
}

/// What the session's own record says that it goes through.
fn noted(task: &TaskRecord, before: Option<&Changing>) -> Option<Changing> {
    let opens = || task.facets.contains_key(RESUME_FACET) || task.headline == REOPENING;
    // Its wrapper is there, and its client isn't yet. A new session says the same.
    let starts = || task.headline.starts_with("Running on ");
    match task.state {
        TaskState::Launching if opens() => Some(Changing::Reopening),
        TaskState::Working if before == Some(&Changing::Reopening) && starts() => {
            Some(Changing::Reopening)
        }
        TaskState::Working if task.headline == LiveActivity::Compacting.label() => {
            Some(Changing::Compacting)
        }
        _ => None,
    }
}

/// Where a session goes. Its wrapper has a place on the next login before it leaves the last one,
/// and it can have both for a moment after the move. So the newest place counts.
fn moves(state: &DaemonState, wrapper: &SessionId, login: &AccountId) -> Option<Change> {
    let now = DaemonState::now_secs();
    let ledger = state.ledger().blocking_read();
    let own = ledger
        .leases()
        .filter(|lease| lease.session_id == *wrapper && lease.expires_at_secs > now);
    let newest = own.max_by_key(|lease| lease.acquired_at_secs)?;
    (newest.account_id != *login).then(|| Change {
        what: Changing::Login(newest.account_id.0.clone()),
        since: newest.acquired_at_secs,
    })
}

impl Change {
    /// Its words, once it has stood for a second. A client that begins something new is through.
    pub(super) fn live(&self, doing: Option<&Doing>, clock: Secs) -> Option<Live> {
        // A client shows by itself how long it compacts. Half of the times it needs three minutes.
        let ends = match self.what {
            Changing::Compacting => Secs::MAX,
            _ => self.since + LONGEST,
        };
        // The times are whole seconds, so two of them are at least one.
        let stands = (self.since + 2..ends).contains(&clock);
        let works = doing.is_some_and(|doing| doing.since > self.since);
        (stands && !works).then(|| Live::Changing(self.what.clone()))
    }
}

#[cfg(test)]
#[path = "change_tests.rs"]
mod tests;
