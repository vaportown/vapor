// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the sessions in view did last.
//!
//! A screen says which sessions it shows. While it is open, their clients' own records are
//! read for it. The words stay in memory and go to that screen, so never log or store one.

use crate::http::Peer;
use crate::state::DaemonState;
use futures_util::future::BoxFuture;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};
use vapor_proto::home::Recent;
use vapor_proto::{AccountId, NATIVE_SESSION_FACET, ProviderKind, TaskRecord};
use vapor_providers::recent::Record;

/// A session's record is read no more often than this.
const PACE: Duration = Duration::from_millis(500);
/// The first reading of many sessions takes long. What it found so far travels after this.
const LONG: Duration = Duration::from_millis(50);
/// How long to wait before looking again for a record that wasn't there.
const MISSING: Duration = Duration::from_secs(2);

/// A screen, known by its process, and the sessions that it has in view.
type Look = (Option<Peer>, watch::Sender<Vec<String>>);

/// What the open screens have in view.
#[derive(Debug, Default)]
pub(super) struct Looks(Mutex<Vec<Look>>);

impl Looks {
    /// A screen that opens has nothing in view until it says so.
    fn open(&self, screen: Option<Peer>) -> watch::Receiver<Vec<String>> {
        let (look, eyes) = watch::channel(Vec::new());
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        looks.retain(|(other, look)| *other != screen && !look.is_closed());
        looks.push((screen, look));
        eyes
    }

    /// Nothing is read for a screen that has no feed.
    pub(super) fn set(&self, screen: Option<Peer>, sessions: Vec<String>) {
        let looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, look)) = looks.iter().find(|(other, _)| *other == screen) {
            let _ = look.send(sessions);
        }
    }
}

/// Reads for one open screen.
pub(super) struct Eyes {
    state: DaemonState,
    look: watch::Receiver<Vec<String>>,
    /// The last words sent stay available while the worker owns the records.
    visible: HashMap<String, Option<Recent>>,
    reading: Option<Reading>,
    seen: HashMap<String, Seen>,
    /// The sessions that have their turn. The last one goes first.
    turn: Vec<String>,
    /// When the next turn begins.
    next: Instant,
}

type Batch = (HashMap<String, Seen>, Vec<String>, Vec<Recent>);
type Reading = BoxFuture<'static, Result<Batch, tokio::task::JoinError>>;

impl Eyes {
    pub(super) fn new(state: &DaemonState, screen: Option<Peer>) -> Self {
        Self {
            state: state.clone(),
            look: state.home_signal().looks.open(screen),
            visible: HashMap::new(),
            reading: None,
            seen: HashMap::new(),
            turn: Vec::new(),
            next: Instant::now(),
        }
    }

    /// Waits until a session has its turn. One that comes into view has it at once, and then
    /// twice a second. While nothing is in view, this waits.
    async fn due(&mut self) {
        while self.turn.is_empty() || self.look.has_changed().unwrap_or(false) {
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
        let mut seen = std::mem::take(&mut self.seen);
        let mut turn = std::mem::take(&mut self.turn);
        for id in &turn {
            self.visible.entry(id.clone()).or_default();
        }
        Box::pin(crate::blocking::run(move || {
            let (start, mut news) = (Instant::now(), Vec::new());
            while start.elapsed() < LONG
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
            self.reading = Some(self.start());
        }
        let read = self.reading.as_mut().unwrap().await;
        self.reading = None;
        // On a busy machine a turn can take longer than the pause after it.
        self.next = Instant::now() + PACE;
        let Ok((mut seen, turn, mut news)) = read else {
            return Vec::new();
        };
        // A session may have closed or left the screen during the read.
        if self.look.has_changed().unwrap_or(false) {
            let look = self.look.borrow();
            self.visible.retain(|id, _| look.contains(id));
        }
        seen.retain(|id, _| self.visible.contains_key(id));
        news.retain(|recent| {
            let Some(shown) = self.visible.get_mut(&recent.session) else {
                return false;
            };
            *shown = Some(recent.clone());
            true
        });
        (self.seen, self.turn) = (seen, turn);
        news
    }

    /// Everything that the screen shows, for when the whole state travels.
    pub(super) fn all(&self) -> Vec<Recent> {
        self.visible.values().flatten().cloned().collect()
    }

    /// The screen dropped the words of these sessions. In view, they come again.
    pub(super) fn forget(&mut self, sessions: &[String]) {
        self.seen.retain(|id, _| !sessions.contains(id));
        self.visible.retain(|id, _| !sessions.contains(id));
    }
}

/// Which conversation a session has, and whose record it is in.
#[derive(PartialEq)]
struct Place {
    client: ProviderKind,
    id: String,
    login: AccountId,
    folder: String,
}

impl Place {
    /// While a session moves, its record names no conversation.
    fn of(task: &TaskRecord) -> Option<Self> {
        let native = task.facets.get(NATIVE_SESSION_FACET)?;
        Some(Self {
            client: serde_json::from_value(native["provider"].clone()).ok()?,
            id: native["id"].as_str()?.to_owned(),
            login: task.conversation_account()?,
            folder: task.cwd.clone(),
        })
    }

    fn find(&self, state: &DaemonState) -> Option<Record> {
        let ledger = state.ledger().blocking_read();
        let login = ledger.get_account(&self.login).cloned();
        // Looking for a file takes longer than others should wait for the logins.
        drop(ledger);
        let login = login.filter(|login| login.provider == self.client)?;
        Record::find(&login, &state.effective_home_dir(), &self.folder, &self.id)
    }
}

/// What was read of one session.
struct Seen {
    /// The last one is read, and the first one is on the screen. After a move that is the old
    /// one, until the new one has words.
    records: Vec<(Place, Record)>,
    seq: u64,
    /// When it was read last.
    last: Instant,
    /// When to look again for a record that wasn't there.
    again: Instant,
}

impl Seen {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            records: Vec::new(),
            seq: 0,
            last: now,
            again: now,
        }
    }

    fn read(&mut self, state: &DaemonState, session: String) -> Option<Recent> {
        self.last = Instant::now();
        let place = Place::of(&state.get_task(&session)?);
        let moved = |place: &Place| self.records.last().is_none_or(|(at, _)| at != place);
        if let Some(place) = place.filter(moved)
            && self.last >= self.again
        {
            self.again = self.last + MISSING;
            if let Some(record) = place.find(state) {
                self.records.truncate(1);
                self.records.push((place, record));
            }
        }
        let (_, record) = self.records.last_mut()?;
        if !record.read().unwrap_or(false) || record.moments().next().is_none() {
            return None;
        }
        self.records.drain(..self.records.len() - 1);
        // It has to rise after a restart, too, because the screen keeps what it drew.
        self.seq = crate::events_v2::now().millis().max(self.seq + 1);
        self.recent(session)
    }

    fn recent(&self, session: String) -> Option<Recent> {
        let (_, record) = self.records.first()?;
        let moments: Vec<_> = record.moments().cloned().collect();
        (!moments.is_empty()).then_some(Recent {
            session,
            seq: self.seq,
            moments,
            more: record.more(),
        })
    }
}

#[cfg(test)]
#[path = "recent_tests.rs"]
pub(super) mod tests;
