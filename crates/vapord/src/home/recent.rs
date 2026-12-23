// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the sessions in view did last.
//!
//! A screen says which sessions it shows. While it is open, their clients' own records are
//! read for it. The words stay in memory and go to that screen, so never log or store one. The
//! start of a first request is the only exception: it names a session that a person started.

use crate::http::Peer;
use crate::state::DaemonState;
use futures_util::future::BoxFuture;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};
use vapor_proto::home::Recent;
use vapor_proto::{AccountId, AccountRecord, NATIVE_SESSION_FACET, ProviderKind};
use vapor_providers::recent::Record;

/// A session's record is read no more often than this.
const PACE: Duration = Duration::from_millis(500);
/// The first reading of many sessions takes long. What it found so far travels after this.
const LONG: Duration = Duration::from_millis(50);
/// How long to wait before looking again for a record that wasn't there.
const MISSING: Duration = Duration::from_secs(2);

/// A request number belongs to just one opening of one screen.
#[derive(Debug)]
struct Look {
    screen: Option<Peer>,
    feed: String,
    last: Option<u64>,
    sessions: watch::Sender<Vec<String>>,
}

/// What the open screens have in view.
#[derive(Debug, Default)]
pub(super) struct Looks(Mutex<Vec<Look>>);

impl Looks {
    fn open(&self, screen: Option<Peer>, feed: String) -> watch::Receiver<Vec<String>> {
        let (sessions, eyes) = watch::channel(Vec::new());
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        looks.retain(|other| other.screen != screen);
        looks.push(Look {
            screen,
            feed,
            last: None,
            sessions,
        });
        eyes
    }

    /// A retry has the same number. Neither it nor a late request can undo a newer look.
    pub(super) fn update(
        &self,
        screen: Option<Peer>,
        sessions: Vec<String>,
        header: Option<&axum::http::HeaderValue>,
    ) {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(look) = looks.iter_mut().find(|look| look.screen == screen) else {
            return;
        };
        if let Some(header) = header {
            let Some((feed, number)) = header.to_str().ok().and_then(|s| s.split_once('.')) else {
                return;
            };
            let Ok(number) = number.parse::<u64>() else {
                return;
            };
            if feed != look.feed || look.last.is_some_and(|last| number <= last) {
                return;
            }
            look.last = Some(number);
        } else if look.last.is_some() {
            // Earlier screens send no number.
            return;
        }
        let _ = look.sessions.send(sessions);
    }
}

/// Reads for one open screen.
pub(super) struct Eyes {
    pub(super) feed: String,
    state: DaemonState,
    look: watch::Receiver<Vec<String>>,
    /// The last words sent stay available while the worker owns the records.
    visible: HashMap<String, Option<Recent>>,
    // The screen keeps words after a tile leaves view. Keep only their source here.
    published: HashMap<String, Place>,
    seq: u64,
    reading: Option<Reading>,
    seen: HashMap<String, Seen>,
    /// The sessions that have their turn. The last one goes first.
    turn: Vec<String>,
    /// When the next turn begins.
    next: Instant,
}

type Batch = (HashMap<String, Seen>, Vec<String>, Vec<Recent>);
type Reading = BoxFuture<'static, Result<Batch, tokio::task::JoinError>>;

impl Drop for Eyes {
    fn drop(&mut self) {
        let looks = &self.state.home_signal().looks;
        let mut looks = looks.0.lock().unwrap_or_else(|e| e.into_inner());
        // A replacement feed might already be open for this process.
        looks.retain(|look| look.feed != self.feed);
    }
}

impl Eyes {
    pub(super) fn new(state: &DaemonState, screen: Option<Peer>) -> Self {
        let feed = crate::rex_link::random();
        Self {
            state: state.clone(),
            look: state.home_signal().looks.open(screen, feed.clone()),
            feed,
            visible: HashMap::new(),
            published: HashMap::new(),
            seq: 0,
            reading: None,
            seen: HashMap::new(),
            turn: Vec::new(),
            next: Instant::now(),
        }
    }

    /// Waits until a session has its turn. One that comes into view has it at once, and then
    /// twice a second. While nothing is in view, this waits.
    async fn due(&mut self) {
        while self.turn.is_empty() || self.look.has_changed().unwrap_or(true) {
            let idle = self.look.borrow().is_empty();
            tokio::select! {
                biased;
                changed = self.look.changed() => if changed.is_err() {
                    // This screen has another feed since.
                    std::future::pending::<()>().await;
                },
                () = tokio::time::sleep_until(self.next), if !idle => {}
            }
            let now = Instant::now();
            let look = self.look.borrow_and_update();
            self.seen.retain(|id, _| look.contains(id));
            self.visible.retain(|id, _| look.contains(id));
            let last = |id: &String| self.seen.get(id).map(|seen| seen.last);
            let rests = |id: &&String| last(id).is_some_and(|last| now < last + PACE);
            self.turn = look.iter().filter(|id| !rests(id)).cloned().collect();
            // One without words goes first, and then the one that waited longest.
            self.turn.sort_by_key(|id| Reverse(last(id)));
        }
    }

    fn start(&mut self) -> Reading {
        let state = self.state.clone();
        let look = self.look.clone();
        let mut seen = std::mem::take(&mut self.seen);
        let mut turn = std::mem::take(&mut self.turn);
        for id in &turn {
            self.visible.entry(id.clone()).or_default();
        }
        Box::pin(crate::blocking::run(move || {
            let (start, mut news) = (Instant::now(), Vec::new());
            while start.elapsed() < LONG
                && matches!(look.has_changed(), Ok(false))
                && let Some(id) = turn.pop()
            {
                let session = seen.entry(id.clone()).or_insert_with(Seen::new);
                news.extend(session.read(&state, id));
            }
            (seen, turn, news)
        }))
    }

    /// The feed can stop waiting at any await and come back to the same read.
    pub(super) async fn news(&mut self) -> Vec<Recent> {
        if self.reading.is_none() {
            self.due().await;
            let cleared = self.clear_moved();
            if !cleared.is_empty() {
                return cleared;
            }
            self.reading = Some(self.start());
        }
        let read = self.reading.as_mut().unwrap().await;
        self.reading = None;
        // On a busy machine a turn can take longer than the pause after it.
        self.next = Instant::now() + PACE;
        let Ok((mut seen, turn, mut news)) = read else {
            return Vec::new();
        };
        self.keep_visible();
        let mut cleared = self.clear_moved();
        seen.retain(|id, _| self.visible.contains_key(id));
        news.retain_mut(|recent| {
            let id = &recent.session;
            let Some(place) = seen.get(id).and_then(|entry| entry.place.as_ref()) else {
                return false;
            };
            // The client may have changed even during the very first read.
            if !place.current(&self.state, id) {
                return false;
            }
            if recent.moments.is_empty() {
                if self.published.remove(id).is_none() {
                    return false;
                }
            } else {
                self.published.insert(id.clone(), place.clone());
            }
            recent.seq = self.next_seq();
            self.visible.insert(id.clone(), Some(recent.clone()));
            true
        });
        (self.seen, self.turn) = (seen, turn);
        news.append(&mut cleared);
        news
    }

    // It has to rise after a restart, too, because the screen keeps what it drew.
    fn next_seq(&mut self) -> u64 {
        self.seq = crate::events_v2::now().millis().max(self.seq + 1);
        self.seq
    }

    /// Withdraw old words without waiting for the replacement file or an outstanding read.
    pub(super) fn clear_moved(&mut self) -> Vec<Recent> {
        let moved: Vec<_> = self
            .published
            .iter()
            .filter(|(id, place)| !place.current(&self.state, id))
            .map(|(id, _)| id.clone())
            .collect();
        self.forget(&moved);
        moved
            .into_iter()
            .map(|session| Recent {
                session,
                seq: self.next_seq(),
                moments: Vec::new(),
                more: false,
                live: Vec::new(),
            })
            .collect()
    }

    /// A look can change while a read runs. Check it before sending either a
    /// snapshot or the result, leaving the new look for `due` to schedule.
    fn keep_visible(&mut self) {
        match self.look.has_changed() {
            Ok(false) => {}
            Ok(true) => {
                let look = self.look.borrow();
                self.visible.retain(|id, _| look.contains(id));
                self.seen.retain(|id, _| self.visible.contains_key(id));
            }
            Err(_) => {
                self.visible.clear();
                self.seen.clear();
                self.published.clear();
            }
        }
    }

    /// Everything that the screen shows, for when the whole state travels.
    pub(super) fn all(&mut self) -> Vec<Recent> {
        self.keep_visible();
        let mut all = self.clear_moved();
        self.published.retain(|id, _| self.visible.contains_key(id));
        all.extend(self.visible.values().flatten().cloned());
        all
    }

    /// The screen dropped the words of these sessions. In view, they come again.
    pub(super) fn forget(&mut self, sessions: &[String]) {
        for id in sessions {
            self.seen.remove(id);
            self.visible.remove(id);
            self.published.remove(id);
        }
    }
}

/// Which conversation a session has, and whose record it is in.
#[derive(Clone)]
struct Place {
    client: ProviderKind,
    id: String,
    login: AccountId,
    folder: String,
}

impl Place {
    fn current(&self, state: &DaemonState, id: &str) -> bool {
        Self::at(state, id).is_some_and(|now| {
            self.client == now.client
                && self.id == now.id
                && self.folder == now.folder
                && self.shares(state, &now.login)
        })
    }

    fn at(state: &DaemonState, id: &str) -> Option<Self> {
        state.with_tasks(|tasks| {
            let task = tasks.by_id(id)?;
            let native = task.facets.get(NATIVE_SESSION_FACET)?;
            // A handoff receipt can precede registration of the new conversation.
            if native["provider"] != task.provider.as_str() {
                return None;
            }
            let place = Self {
                client: task.provider,
                id: native["id"].as_str()?.to_owned(),
                login: task.conversation_account()?,
                folder: task.cwd.clone(),
            };
            task.account_id
                .as_ref()
                .is_none_or(|login| place.shares(state, login))
                .then_some(place)
        })?
    }

    fn shares(&self, state: &DaemonState, login: &AccountId) -> bool {
        if self.login == *login {
            return true;
        }
        // Two logins can share the same client profile and therefore the same record.
        let Ok(ledger) = state.ledger().try_read() else {
            return false;
        };
        let profile = |id| {
            ledger
                .get_account(id)
                .filter(|row| row.provider == self.client)
        };
        matches!((profile(&self.login), profile(login)),
            (Some(a), Some(b)) if a.config_dir == b.config_dir)
    }

    fn find(&self, state: &DaemonState) -> Option<Record> {
        self.find_with(state, &self.account(state)?)
    }

    fn account(&self, state: &DaemonState) -> Option<AccountRecord> {
        let ledger = state.ledger().blocking_read();
        let login = ledger.get_account(&self.login).cloned();
        login.filter(|login| login.provider == self.client)
    }

    /// Looking for a file takes longer than others should wait for the logins.
    fn find_with(&self, state: &DaemonState, login: &AccountRecord) -> Option<Record> {
        Record::find(login, &state.effective_home_dir(), &self.folder, &self.id)
    }
}

/// What the person asked first in the conversation that this session has.
pub(super) fn first_request(state: &DaemonState, session: &str) -> Option<String> {
    Place::at(state, session)?.find(state)?.first_request()
}

/// Whether nobody asked for anything in the conversation that this session has. Claude Code
/// keeps no record of such a one. Without its login nobody can tell.
pub(super) fn is_unused(state: &DaemonState, session: &str) -> bool {
    let Some(place) = Place::at(state, session) else {
        return false;
    };
    let Some(login) = place.account(state) else {
        return false;
    };
    let record = place.find_with(state, &login);
    record.is_none_or(|record| !record.is_used())
}

/// What was read of one session.
struct Seen {
    place: Option<Place>,
    record: Option<Record>,
    /// When it was read last.
    last: Instant,
    /// When to look again for a record that wasn't there.
    again: Instant,
}

impl Seen {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            place: None,
            record: None,
            last: now,
            again: now,
        }
    }

    fn read(&mut self, state: &DaemonState, session: String) -> Option<Recent> {
        self.last = Instant::now();
        if self
            .place
            .as_ref()
            .is_none_or(|old| !old.current(state, &session))
        {
            self.record = None;
            self.again = self.last;
            self.place = Place::at(state, &session);
        }
        if self.record.is_none() && self.last >= self.again {
            self.again = self.last + MISSING;
            self.record = self.place.as_ref()?.find(state);
        }
        let record = self.record.as_mut()?;
        record.follow_rollout(|| self.place.as_ref()?.find(state));
        let moments = match record.read() {
            Ok(true) => record.moments().collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.record = None;
                Vec::new()
            }
            _ => return None,
        };
        Some(Recent {
            session,
            seq: 0,
            more: !moments.is_empty() && self.record.as_ref().is_some_and(Record::more),
            moments,
            live: Vec::new(),
        })
    }
}

#[cfg(test)]
#[path = "recent_tests.rs"]
pub(super) mod tests;
