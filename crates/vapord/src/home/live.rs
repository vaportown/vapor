// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What goes on right now in each row that a screen shows, such as `cargo test`.
//!
//! `recent` finds the facts. Here they become a line that a person can read in peace. The words
//! go to the screen that asks and nowhere else, so never log or store one.

mod change;
mod pull;
mod sights;

use super::recent::View;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;
use vapor_proto::home::{Live, Now, Secs, Session, SessionState};
use vapor_providers::recent::Doing;

pub(super) use change::{Change, Changes};
pub(super) use pull::{Pull, Pulls, landing_line};
pub(super) use sights::Sights;
pub(crate) use sights::sight;

/// What passes sooner than this never shows.
const STANDS: Duration = Duration::from_secs(1);
/// What a client does changes on the screen no more often than this.
const PACE: Duration = Duration::from_secs(2);
/// An agent thinks about what it did last. After these seconds that says nothing any more.
const AFTER: Secs = 10;

/// Everything that was read for one line.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Facts {
    pub(super) change: Option<Change>,
    pub(super) steps: Vec<Live>,
    pub(super) pulls: Vec<Pull>,
    /// What a terminal shows goes on right now. A record can know only what has ended.
    pub(super) runs: Option<Doing>,
    pub(super) doing: Option<Doing>,
    pub(super) beside: u32,
    pub(super) output: Option<Live>,
}

/// The lines of what one screen shows.
#[derive(Default)]
pub(super) struct Lines {
    lines: HashMap<String, Line>,
    /// The sessions that exist, and whether each is at work.
    working: HashMap<String, bool>,
    /// The look that these are for.
    look: u64,
}

#[derive(Default)]
struct Line {
    /// Nothing before the first reading.
    facts: Option<Facts>,
    calm: Calm,
    /// What the screen has. A new look makes it uncertain.
    sent: Option<Vec<Live>>,
}

impl Lines {
    /// The screen says what it shows. It drops the line of a row that leaves its view, and two
    /// looks can arrive as one. So a line that seems to stay can be missing there, and all of
    /// them travel again.
    pub(super) fn look(&mut self, view: &View) {
        if std::mem::replace(&mut self.look, view.count) == view.count {
            return;
        }
        self.keep(view);
        for id in view.all() {
            self.lines.entry(id.clone()).or_default().sent = None;
        }
    }

    /// Drops the lines of rows that aren't in view.
    pub(super) fn keep(&mut self, view: &View) {
        self.lines.retain(|id, _| view.contains(id));
    }

    pub(super) fn sessions(&mut self, sessions: &[Session]) {
        let working = |s: &Session| (s.id.clone(), s.state == SessionState::Working);
        self.working = sessions.iter().map(working).collect();
    }

    pub(super) fn read(&mut self, id: &str, facts: Facts) {
        if let Some(line) = self.lines.get_mut(id) {
            line.facts = Some(facts);
        }
    }

    /// These sessions are gone or have another conversation, so what was read isn't theirs.
    pub(super) fn forget(&mut self, sessions: &[String]) {
        for id in sessions {
            if let Some(line) = self.lines.get_mut(id) {
                line.facts = None;
                line.calm = Calm::default();
            }
        }
    }

    /// The lines that differ from what the screen has. An empty one says that nothing goes on.
    pub(super) fn news(&mut self, now: Instant, clock: Secs) -> Vec<Now> {
        let mut news = Vec::new();
        for (id, line) in &mut self.lines {
            let Some(working) = self.working.get(id) else {
                // The screen dropped the line with the session.
                line.sent = None;
                line.rest();
                continue;
            };
            let Some(live) = line.live(*working, now, clock) else {
                continue;
            };
            if line.sent.as_ref() != Some(&live) {
                line.sent = Some(live.clone());
                let id = id.clone();
                news.push(Now { id, live });
            }
        }
        news
    }

    /// Every line that isn't empty, for a screen that begins with nothing.
    pub(super) fn all(&mut self, now: Instant, clock: Secs) -> Vec<Now> {
        self.lines.values_mut().for_each(|line| line.sent = None);
        let mut all = self.news(now, clock);
        all.retain(|now| !now.live.is_empty());
        all
    }
}

/// A pane already shows the client's terminal. Use its reports and watch
/// results while it works. Only a settled pane checks its own last answer.
#[derive(Default)]
pub(super) struct Pane {
    changes: Changes,
    pulls: Pulls,
    pub(super) answer: super::recent::PaneAnswer,
}

impl Pane {
    pub(super) fn read(&mut self, state: &crate::state::DaemonState, row: &Session) -> Vec<Live> {
        let (beside, runs) = Sights::read(state, &row.id);
        let clock = crate::state::DaemonState::now_secs();
        if let Some(change) = self.changes.read(state, &row.id)
            && let Some(live) = change.live(runs.as_ref(), clock)
        {
            // A pending switch can name another login. The pane has no address book.
            return vec![match live {
                Live::Changing(vapor_proto::home::Changing::Login(_)) => {
                    Live::Changing(vapor_proto::home::Changing::Switching)
                }
                other => other,
            }];
        }
        let mut live: Vec<_> = self
            .pulls
            .read(state, &row.id)
            .iter()
            .filter_map(|p| p.live(clock))
            .collect();
        if row.state == SessionState::Working {
            live.extend(runs.map(|doing| Live::Doing(doing.what)));
            live.extend((beside > 0).then_some(Live::Beside(beside)));
        }
        live
    }
}

impl Line {
    fn live(&mut self, working: bool, now: Instant, clock: Secs) -> Option<Vec<Live>> {
        let facts = self.facts.as_ref()?;
        let doing = facts.runs.as_ref().or(facts.doing.as_ref());
        let change = facts.change.as_ref();
        if let Some(change) = change.and_then(|change| change.live(doing, clock)) {
            // Nothing else goes on until it is through.
            self.calm = Calm::default();
            return Some(vec![change]);
        }
        let mut live = if working {
            facts.steps.clone()
        } else {
            Vec::new()
        };
        // A pull request goes on, or ends, after the turn.
        live.extend(facts.pulls.iter().filter_map(|pull| pull.live(clock)));
        if working {
            let doing = self.calm.show(doing, now, clock);
            live.extend(doing.map(Live::Doing));
            live.extend(facts.output.clone());
            live.extend((facts.beside > 0).then_some(Live::Beside(facts.beside)));
        } else {
            self.rest();
        }
        Some(live)
    }

    /// It waits, for a prompt or for an answer. The next turn begins anew, and with what is read
    /// then: a client that died leaves its last call open in the record.
    fn rest(&mut self) {
        self.calm = Calm::default();
        if let Some(facts) = &mut self.facts {
            (facts.runs, facts.doing) = (None, None);
            facts.output = None;
        }
    }
}

/// Lets words change only as fast as a person can read them.
#[derive(Default)]
struct Calm {
    shown: Option<String>,
    changed: Option<Instant>,
    /// What the facts say, and when that may show.
    next: Option<(Option<String>, Instant)>,
}

impl Calm {
    fn show(&mut self, doing: Option<&Doing>, now: Instant, clock: Secs) -> Option<String> {
        let over = |doing: &Doing| doing.ended.is_some_and(|ended| clock >= ended + AFTER);
        let what = doing.filter(|doing| !over(doing)).map(|doing| &doing.what);
        if self
            .next
            .as_ref()
            .is_none_or(|(next, _)| next.as_ref() != what)
        {
            // The times are whole seconds, so two of them are at least one.
            let stood = doing.is_some_and(|doing| clock >= doing.since + 2);
            let from = if stood { now } else { now + STANDS };
            self.next = Some((what.cloned(), from));
        }
        if let Some((next, from)) = &self.next
            && *next != self.shown
            && now >= *from
            && self.changed.is_none_or(|changed| now >= changed + PACE)
        {
            self.shown.clone_from(next);
            self.changed = Some(now);
        }
        self.shown.clone()
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
