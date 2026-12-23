// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What happens to a session itself: it moves to another login, or Vapor opens it again.

use crate::{state::DaemonState, tasks::REOPENING};
use vapor_proto::home::{Changing, Live, Secs};
use vapor_proto::{AccountId, RESUME_FACET, SessionId, TaskRecord, TaskState};
use vapor_providers::recent::Doing;

/// Nothing here takes longer. What nobody ended says nothing any more after this.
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
        let reopened = matches!(&before, Some(change) if change.what == Changing::Reopening);
        let task = state.with_tasks(|tasks| {
            let task = tasks.by_id(session)?;
            let opens = reopens(task, reopened).then_some(task.updated_at_secs);
            Some((opens, task.session_id.clone(), task.account_id.clone()))
        });
        let (opens, wrapper, login) = task.flatten()?;
        let mut change = match opens {
            Some(since) => Change {
                what: Changing::Reopening,
                since,
            },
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

/// Whether the client of a conversation that Vapor opens again isn't there yet. Its wrapper
/// comes first, and then the record says the same as for a new session. `before` tells them apart.
fn reopens(task: &TaskRecord, before: bool) -> bool {
    match task.state {
        TaskState::Launching => {
            task.facets.contains_key(RESUME_FACET) || task.headline == REOPENING
        }
        TaskState::Working => before && task.headline.starts_with("Running on "),
        _ => false,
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
        // The times are whole seconds, so two of them are at least one.
        let stands = (self.since + 2..self.since + LONGEST).contains(&clock);
        let works = doing.is_some_and(|doing| doing.since > self.since);
        (stands && !works).then(|| Live::Changing(self.what.clone()))
    }
}

#[cfg(test)]
#[path = "change_tests.rs"]
mod tests;
