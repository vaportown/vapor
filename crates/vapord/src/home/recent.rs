// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the sessions in view did last, and the facts for their live lines.
//!
//! A screen says which sessions it shows. While it is open, their clients' own records are
//! read for it. The words stay in memory and go to that screen, so never log or store one. The
//! start of a first request is the only exception: it names a session that a person started.

mod opencode;

use super::live::{Changes, Facts, Lines, Pulls, Sights};
use crate::http::Peer;
use crate::state::DaemonState;
use futures_util::future::BoxFuture;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};
use vapor_proto::home::{Family, Moment, Now, Recent, RecentTurn, Secs, Session};
use vapor_proto::{AccountId, AccountRecord, NATIVE_SESSION_FACET, ProviderKind};
use vapor_providers::recent::Record;
use vapor_store::locks::Mutex;

/// A session's record is read no more often than this.
const PACE: Duration = Duration::from_millis(500);
/// The first reading of many sessions takes long. What it found so far travels after this.
const LONG: Duration = Duration::from_millis(50);
/// How long to wait before looking again for a record that wasn't there.
const MISSING: Duration = Duration::from_secs(2);

/// What a screen shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct View {
    pub(super) detail: bool,
    pub(super) drafts: Vec<String>,
    /// These have room for what the session did last.
    pub(super) tiles: Vec<String>,
    /// These have a row, and a live line in it.
    pub(super) rows: Vec<String>,
    /// How many looks came before. Two that say the same are two all the same.
    pub(super) count: u64,
}

impl View {
    /// [sessions.open] Only the selected session gets the full text.
    fn selected(&self) -> Option<&String> {
        self.tiles.first().filter(|_| self.detail)
    }

    fn keep_tile(&self, id: &String, recent: &mut Option<Recent>) -> bool {
        if !self.tiles.contains(id) {
            return false;
        }
        if self.selected() != Some(id)
            && let Some(recent) = recent
        {
            recent.keep_preview();
        }
        true
    }

    /// Everything in view, each once.
    pub(super) fn all(&self) -> impl Iterator<Item = &String> {
        let rows = self.rows.iter().filter(|id| !self.tiles.contains(id));
        self.tiles.iter().chain(rows)
    }

    pub(super) fn contains(&self, id: &String) -> bool {
        self.tiles.contains(id) || self.rows.contains(id)
    }
}

/// A request number belongs to just one opening of one screen.
#[derive(Debug)]
struct Look {
    screen: Option<Peer>,
    feed: String,
    last: Option<u64>,
    view: watch::Sender<View>,
}

/// What the open screens have in view.
#[derive(Debug, Default)]
pub(super) struct Looks(Mutex<Vec<Look>>);

/// A screen can reconnect after Rex reports its process. Give it time to
/// open a feed, but don't wait indefinitely for a different Vapor command.
pub(crate) async fn screen_pids(state: &DaemonState, waiting: &[u32], grace: Duration) -> Vec<u32> {
    let signal = state.home_signal();
    let until = Instant::now() + grace;
    loop {
        let opened = signal.screen_opened.notified();
        let pids: Vec<_> = signal
            .looks
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|look| match look.screen {
                Some(Peer::Process(pid)) => Some(pid),
                _ => None,
            })
            .collect();
        if waiting.is_empty()
            || pids.iter().any(|pid| waiting.contains(pid))
            || tokio::time::timeout_at(until, opened).await.is_err()
        {
            return pids;
        }
    }
}

impl Looks {
    /// Only a session opened in the reader needs a fuel history.
    pub(super) fn readers(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|look| look.view.borrow().selected().cloned())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// [sessions.open] An empty Rex prompt says nothing about a second editor.
    pub(super) fn working_in(&self, session: &str) -> bool {
        self.any_view(|view| {
            view.selected().is_some_and(|id| id == session)
                || view.drafts.iter().any(|id| id == session)
        })
    }

    pub(super) fn has_draft(&self, session: &str) -> bool {
        self.any_view(|view| view.drafts.iter().any(|id| id == session))
    }

    fn any_view(&self, matches: impl Fn(&View) -> bool) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|look| matches(&look.view.borrow()))
    }

    pub(super) fn any(&self) -> bool {
        !self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(super) fn open(&self, screen: Option<Peer>, feed: String) -> watch::Receiver<View> {
        let (view, eyes) = watch::channel(View::default());
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        looks.retain(|other| other.screen != screen);
        looks.push(Look {
            screen,
            feed,
            last: None,
            view,
        });
        eyes
    }

    /// A retry has the same number. Neither it nor a late request can undo a newer look.
    /// Say whether this screen started or stopped reading a session.
    pub(super) fn update(
        &self,
        screen: Option<Peer>,
        mut view: View,
        header: Option<&axum::http::HeaderValue>,
    ) -> bool {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(look) = looks.iter_mut().find(|look| look.screen == screen) else {
            return false;
        };
        if let Some(header) = header {
            let Some((feed, number)) = header.to_str().ok().and_then(|s| s.split_once('.')) else {
                return false;
            };
            let Ok(number) = number.parse::<u64>() else {
                return false;
            };
            if feed != look.feed || look.last.is_some_and(|last| number <= last) {
                return false;
            }
            look.last = Some(number);
        } else if look.last.is_some() {
            // Earlier screens send no number.
            return false;
        }
        let changed = look.view.borrow().selected() != view.selected();
        look.view.send_modify(|last| {
            view.count = last.count + 1;
            *last = view;
        });
        changed
    }
}

/// Reads for one open screen.
pub(super) struct Eyes {
    pub(super) feed: String,
    state: DaemonState,
    look: watch::Receiver<View>,
    lines: Lines,
    /// The last words sent stay available while the worker owns the records.
    visible: HashMap<String, Option<Recent>>,
    /// Completion times in the session list this screen has received.
    finished: HashMap<String, Secs>,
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

/// What came of a turn: the records, who waits for the next one, and what was found.
type Batch = (HashMap<String, Seen>, Vec<String>, Vec<Found>);
type Found = (String, Option<Recent>, Facts);
type Reading = BoxFuture<'static, Result<Batch, tokio::task::JoinError>>;

/// What changed for the screen.
#[derive(Default)]
pub(super) struct News {
    pub(super) recent: Vec<Recent>,
    pub(super) live: Vec<Now>,
}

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
        let look = state.home_signal().looks.open(screen, feed.clone());
        state.home_signal().screen_opened.notify_waiters();
        Self {
            state: state.clone(),
            look,
            feed,
            lines: Lines::default(),
            visible: HashMap::new(),
            finished: HashMap::new(),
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
            let idle = self.look.borrow().all().next().is_none();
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
            self.lines.look(&look);
            self.visible.retain(|id, recent| look.keep_tile(id, recent));
            self.seen.retain(|id, seen| seen.stays(id, &look));
            let last = |id: &String| {
                let seen = self.seen.get(id)?;
                // A row that gets a tile has no words yet, however lately it was read.
                (seen.tile || !look.tiles.contains(id)).then_some(seen.last)
            };
            let rests = |id: &&String| last(id).is_some_and(|last| now < last + PACE);
            self.turn = look.all().filter(|id| !rests(id)).cloned().collect();
            // One without words goes first, and then the one that waited longest.
            self.turn
                .sort_by_key(|id| (look.selected() == Some(id), Reverse(last(id))));
        }
    }

    fn start(&mut self) -> Reading {
        let state = self.state.clone();
        let look = self.look.clone();
        let mut seen = std::mem::take(&mut self.seen);
        let mut turn = std::mem::take(&mut self.turn);
        let view = look.borrow().clone();
        for id in turn.iter().filter(|id| view.tiles.contains(id)) {
            self.visible.entry(id.clone()).or_default();
        }
        Box::pin(crate::blocking::run(move || {
            let (start, mut found) = (Instant::now(), Vec::new());
            while start.elapsed() < LONG
                && matches!(look.has_changed(), Ok(false))
                && let Some(id) = turn.pop()
            {
                let session = seen.entry(id.clone()).or_insert_with(Seen::new);
                session.detail = (view.selected() == Some(&id)).then_some(view.count);
                let opening = session.detail.is_some() && !session.tile;
                let recent = session.read(&state, &id, view.tiles.contains(&id));
                // Send the first window before reading other tiles or older messages.
                // Only a new selection earns an extra turn, even if the file keeps changing.
                if opening && session.record.as_ref().is_some_and(Record::more) {
                    turn.push(id.clone());
                }
                let facts = session.facts(&state, &id);
                found.push((id, recent, facts));
                if opening {
                    break;
                }
            }
            (seen, turn, found)
        }))
    }

    /// The feed can stop waiting at any await and come back to the same read.
    pub(super) async fn news(&mut self) -> News {
        if self.reading.is_none() {
            self.due().await;
            let recent = self.clear_moved();
            if !recent.is_empty() {
                let live = Vec::new();
                return News { recent, live };
            }
            self.reading = Some(self.start());
        }
        let read = self.reading.as_mut().unwrap().await;
        self.reading = None;
        // On a busy machine a turn can take longer than the pause after it.
        self.next = Instant::now() + PACE;
        let Ok((mut seen, turn, found)) = read else {
            return News::default();
        };
        self.keep_visible();
        let cleared = self.clear_moved();
        {
            let look = self.look.borrow();
            // What the screen dropped during this read comes again from the start.
            let kept = |id: &String| !look.tiles.contains(id) || self.visible.contains_key(id);
            // [sessions.open] A read can finish on either side of the
            // session change. Retry it if the screen has a different
            // receipt, so the transition to Done cannot erase its answer.
            seen.retain(|id, seen| {
                seen.stays(id, &look)
                    && kept(id)
                    && seen.finished.map(|(at, _)| at) == self.finished.get(id).copied()
            });
        }
        let mut news = Vec::new();
        for (id, recent, mut facts) in found {
            let Some(entry) = seen.get(&id) else {
                continue;
            };
            // The client may have changed even during the very first read. What its terminal
            // shows is there before anybody knows its conversation.
            let place = entry.place.as_ref();
            let place = place.filter(|place| place.current(&self.state, &id));
            if place.is_none() {
                facts.doing = None;
                facts.output = None;
            }
            self.lines.read(&id, facts);
            // It may be just a row by now.
            let recent = recent.filter(|_| self.visible.contains_key(&id));
            let (Some(place), Some(mut recent)) = (place, recent) else {
                continue;
            };
            if recent.moments.is_empty() {
                if self.published.remove(&id).is_none() && entry.finished.is_none() {
                    continue;
                }
            } else {
                self.published.insert(id.clone(), place.clone());
            }
            recent.seq = self.next_seq();
            self.visible.insert(id, Some(recent.clone()));
            news.push(recent);
        }
        (self.seen, self.turn) = (seen, turn);
        news.extend(cleared);
        News {
            recent: news,
            live: self.live(),
        }
    }

    /// The live lines that changed since the screen got them.
    fn live(&mut self) -> Vec<Now> {
        self.lines.news(Instant::now(), clock())
    }

    /// A session's state decides what its line can say. This has the lines that change with it,
    /// so that both travel together.
    pub(super) fn sessions(&mut self, sessions: &[Session]) -> Vec<Now> {
        self.keep_visible();
        let finished: HashMap<_, _> = sessions
            .iter()
            .filter(|s| s.finished())
            .map(|s| (s.id.clone(), s.updated))
            .collect();
        // A full refresh can include the last words even during a read.
        for (id, recent) in &mut self.visible {
            if self.finished.get(id) != finished.get(id) {
                *recent = None;
            }
        }
        self.finished = finished;
        self.lines.sessions(sessions);
        self.live()
    }

    /// Every line that has something to say, for when the whole state travels.
    pub(super) fn all_live(&mut self) -> Vec<Now> {
        self.lines.all(Instant::now(), clock())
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
                turn: None,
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
                self.visible.retain(|id, recent| look.keep_tile(id, recent));
                self.seen.retain(|id, seen| seen.stays(id, &look));
                self.lines.keep(&look);
            }
            Err(_) => {
                self.visible.clear();
                self.seen.clear();
                self.published.clear();
                self.lines.keep(&View::default());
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
        self.lines.forget(sessions);
    }
}

/// One held pane request. Keep the file position through unrelated Home
/// changes and drop the record with the request.
#[derive(Default)]
pub(super) struct PaneAnswer(Option<(Place, Record)>);

impl PaneAnswer {
    /// [sessions.live] The last generated summary can belong to an earlier
    /// turn. Keep the words and the label together in this pane's copy.
    pub(super) fn summarize(
        &mut self,
        state: &DaemonState,
        session: &mut Session,
        expanded: bool,
    ) -> bool {
        let Some(last) = self.read(state, &session.id, expanded) else {
            return false;
        };
        session.summary_at = None;
        session.summary = if expanded {
            last.text
        } else {
            vapor_core::activity::shorten_message(&last.text)
        };
        last.kind == vapor_proto::home::MomentKind::Said
    }

    /// Never search past an unanswered request.
    fn read(&mut self, state: &DaemonState, id: &str, expanded: bool) -> Option<Moment> {
        use vapor_proto::home::MomentKind;
        if self
            .0
            .as_ref()
            .is_some_and(|(place, _)| !place.current(state, id))
        {
            self.0 = None;
        }
        if self.0.is_none() {
            let place = Place::at(state, id)?;
            if place.opencode.is_some() {
                let last = opencode::latest(&state.effective_home_dir(), &place, expanded)?;
                return (matches!(last.kind, MomentKind::Said | MomentKind::Update)
                    && !last.open
                    && !last.text.trim().is_empty()
                    && place.current(state, id))
                .then_some(last);
            }
            let record = place.find(state)?;
            self.0 = Some((
                place,
                if expanded {
                    record.for_detail()
                } else {
                    record
                },
            ));
        }
        let (place, record) = self.0.as_mut()?;
        record.follow_rollout(|| place.find(state));
        if record.read(false).is_err() {
            self.0 = None;
            return None;
        }
        if record.doing().is_some_and(|run| run.ended.is_none()) || record.beside() > 0 {
            return None;
        }
        let last = record.last_reply()?;
        place.current(state, id).then_some(last)
    }
}

/// The local companion reads one bounded transcript without leaving a screen open.
pub(super) fn conversation(
    state: &DaemonState,
    id: &str,
) -> Option<Vec<vapor_proto::home::Moment>> {
    let place = Place::at(state, id)?;
    let moments = if place.opencode.is_some() {
        opencode::read(&state.effective_home_dir(), &place, true)?
    } else {
        let mut record = place.find(state)?.for_detail();
        read_detail(&mut record).ok()?;
        record.moments()
    };
    place.current(state, id).then_some(moments)
}

/// At most the three bounded windows, even when the record is replaced mid-read.
fn read_detail(record: &mut Record) -> std::io::Result<bool> {
    let mut changed = false;
    for _ in 0..3 {
        changed |= record.read(true)?;
        if !record.more() {
            break;
        }
    }
    Ok(changed)
}

/// The time in whole seconds, as the records have it.
fn clock() -> Secs {
    crate::events_v2::now().millis() / 1000
}

/// Which conversation a session has, and whose record it is in.
#[derive(Clone)]
struct Place {
    client: ProviderKind,
    opencode: Option<opencode::Source>,
    id: String,
    login: AccountId,
    folder: String,
}

impl Place {
    fn current(&self, state: &DaemonState, id: &str) -> bool {
        Self::at(state, id).is_some_and(|now| {
            self.client == now.client
                && self.opencode == now.opencode
                && self.id == now.id
                && self.folder == now.folder
                && self.shares(state, &now.login)
        })
    }

    fn at(state: &DaemonState, id: &str) -> Option<Self> {
        state.with_tasks(|tasks| {
            let task = tasks.by_id(id)?;
            if task.uses_connection() {
                return None;
            }
            let native = task.facets.get(NATIVE_SESSION_FACET)?;
            // A handoff receipt can precede registration of the new conversation.
            if native["provider"] != task.provider.as_str() {
                return None;
            }
            let id = native["id"].as_str()?;
            let login = task.conversation_account()?;
            let opencode = if login.0 == super::models::OPENCODE {
                if task.provider != ProviderKind::Claude
                    || !vapor_providers::opencode::session_id(id)
                {
                    return None;
                }
                Some(
                    match vapor_proto::dispatch::Started::of(task).map(|s| s.family) {
                        Some(Family::Local) => opencode::Source::Local,
                        Some(f) if f.client() == vapor_proto::home::Client::OpenCode => {
                            opencode::Source::OpenRouter
                        }
                        None => opencode::Source::Unknown,
                        _ => return None,
                    },
                )
            } else {
                None
            };
            let place = Self {
                client: task.provider,
                opencode,
                id: id.to_owned(),
                login,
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

/// [sessions.open] Share the live reader's checks on ownership and login.
/// A profile switch during the read invalidates all replies from this source.
pub(super) fn replies(
    state: &DaemonState,
    session: &str,
    provider: ProviderKind,
    native: &str,
    files: &mut vapor_providers::recent::replies::Reader,
) -> Option<vapor_providers::recent::replies::History> {
    let place = Place::at(state, session)?;
    if place.client != provider || place.id != native {
        return None;
    }
    let home = state.effective_home_dir();
    let history = if place.opencode.is_some() {
        opencode::replies(&home, &place)?
    } else {
        let login = place.account(state)?;
        if !crate::trail::local_enrollment(&login, state.host_id()) {
            return None;
        }
        let result =
            vapor_providers::recent::replies::read(files, &login, &home, &place.folder, &place.id)?;
        let current = place.account(state)?;
        if login.config_dir != current.config_dir
            || !crate::trail::local_enrollment(&current, state.host_id())
        {
            return None;
        }
        result
    };
    place.current(state, session).then_some(history)
}

/// What the person asked first in the conversation that this session has.
pub(super) fn first_request(state: &DaemonState, session: &str, source: &str) -> Option<String> {
    let place = Place::at(state, session)?;
    // Read only the record whose history exclusions the caller inspected.
    if crate::trail::trail_session_id(place.client.as_str(), &place.id)? != source {
        return None;
    }
    place.find(state)?.first_request()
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

/// Compare against a complete final answer read from the native conversation.
/// If it has changed since the wrapper saw it, keep the pane and its draft.
pub(super) fn matches_finish(
    state: &DaemonState,
    session: &str,
    asked: [u8; 32],
    digest: [u8; 32],
) -> bool {
    use sha2::{Digest, Sha256};
    let read = || {
        let mut record = Place::at(state, session)?.find(state)?.for_receipt();
        read_detail(&mut record).ok()?;
        if record.beside() > 0 || record.doing().is_some() {
            return None;
        }
        let moments = record.moments();
        if moments.iter().any(|m| m.open) {
            return None;
        }
        let request = moments
            .iter()
            .rev()
            .find(|m| m.kind == vapor_proto::home::MomentKind::Asked)?;
        let last = moments.last()?;
        (<[u8; 32]>::from(Sha256::digest(request.text.trim().as_bytes())) == asked
            && matches_final(last, digest)
            && vapor_core::completion::candidate(&request.text, &last.text, true).is_some())
        .then_some(())
    };
    read().is_some()
}

fn matches_final(moment: &vapor_proto::home::Moment, digest: [u8; 32]) -> bool {
    use sha2::{Digest, Sha256};
    moment.kind == vapor_proto::home::MomentKind::Said
        && !moment.open
        && <[u8; 32]>::from(Sha256::digest(moment.text.trim().as_bytes())) == digest
}

/// What was read of one session.
struct Seen {
    /// A change to or from Done also changes what that look can see.
    finished: Option<(Secs, [u8; 32])>,
    /// The look that requested the full answer, if this was the selected session.
    detail: Option<u64>,
    place: Option<Place>,
    record: Option<Record>,
    open_words: Vec<Moment>,
    changes: Changes,
    pulls: Pulls,
    /// Whether the screen had room for its words at the last reading.
    tile: bool,
    /// When it was read last.
    last: Instant,
    /// When to look again for a record that wasn't there.
    again: Instant,
}

impl Seen {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            detail: None,
            finished: None,
            place: None,
            record: None,
            open_words: Vec::new(),
            changes: Changes::default(),
            pulls: Pulls::default(),
            tile: false,
            last: now,
            again: now,
        }
    }

    /// Whether it is still in view. One that lost its tile gets its words again with the next.
    fn stays(&mut self, id: &String, look: &View) -> bool {
        if self.detail.is_some() != (look.selected() == Some(id)) {
            return false;
        }
        // The link can skip a switch away and back. On a new look, send the selected
        // record's cached words even when the file is unchanged. Ordinary polls stay quiet.
        self.tile &= look.tiles.contains(id) && self.detail.is_none_or(|count| count == look.count);
        look.contains(id)
    }

    fn facts(&mut self, state: &DaemonState, session: &str) -> Facts {
        let (beside, runs) = Sights::read(state, session);
        // Each client says it in one of the two places.
        let recorded = self.record.as_mut().map_or(0, Record::beside);
        Facts {
            change: self.changes.read(state, session),
            pulls: self.pulls.read(state, session),
            steps: self.record.as_mut().map_or_else(Vec::new, |record| {
                record.steps(std::time::SystemTime::now())
            }),
            runs,
            doing: self.record.as_ref().and_then(Record::doing),
            output: self
                .record
                .as_ref()
                .and_then(|record| record.last_output(clock())),
            beside: beside.max(recorded),
        }
    }

    fn find(&self, state: &DaemonState) -> Option<Record> {
        let record = self.place.as_ref()?.find(state)?;
        Some(if self.finished.is_some() {
            record.for_receipt()
        } else if self.detail.is_some() {
            record.for_detail()
        } else {
            record
        })
    }

    /// Reads what is new, and gives the words of a session that has a tile when they changed.
    fn read(&mut self, state: &DaemonState, session: &str, tile: bool) -> Option<Recent> {
        // What was read for the row is enough to begin with. The next reading goes further back.
        let finished = state
            .with_tasks(|tasks| super::finish::receipt(tasks.by_id(session)?))
            .flatten();
        let changed = self.finished != finished;
        if changed {
            self.finished = finished;
            self.record = None;
            self.again = Instant::now();
        }
        let opened = (!std::mem::replace(&mut self.tile, tile) || changed) && tile;
        self.last = Instant::now();
        if self
            .place
            .as_ref()
            .is_none_or(|old| !old.current(state, session))
        {
            self.record = None;
            self.open_words.clear();
            self.again = self.last;
            self.place = Place::at(state, session);
        }
        // [sessions.open] A saved result cannot change under the same
        // receipt. Read only the latest window when its card comes into
        // view. Opening the reader starts a separate, full read.
        if self.finished.is_some() && self.detail.is_none() && !opened {
            return None;
        }
        if let Some(place) = self.place.as_ref().filter(|p| p.opencode.is_some()) {
            if !tile {
                self.open_words.clear();
                return None;
            }
            let moments = opencode::read(&state.effective_home_dir(), place, self.detail.is_some())
                .unwrap_or_default();
            if !opened && self.open_words == moments {
                return None;
            }
            self.open_words.clone_from(&moments);
            return Some(Recent {
                session: session.to_owned(),
                seq: 0,
                more: false,
                turn: None,
                moments,
            });
        }
        if self.record.is_none() && self.last >= self.again {
            self.again = self.last + MISSING;
            self.record = self.find(state);
        }
        if self.finished.is_some() && self.record.is_none() && opened {
            return Some(Recent {
                session: session.to_owned(),
                seq: 0,
                moments: vec![],
                more: false,
                turn: None,
            });
        }
        let record = self.record.as_mut()?;
        record.follow_rollout(|| self.place.as_ref()?.find(state));
        let read = if self.detail.is_some() && !opened {
            read_detail(record)
        } else {
            record.read(tile && !opened)
        };
        let moments = match read {
            Ok(new) if tile && (new || opened) => record.moments(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.record = None;
                Vec::new()
            }
            _ => return None,
        };
        let turn = self.record.as_ref().map(Record::recent_turn);
        if let Some((_, digest)) = self.finished {
            // Never substitute a summary or a newer turn for this result.
            let last = moments
                .into_iter()
                .enumerate()
                .rev()
                .find(|(_, m)| matches_final(m, digest));
            let pinned = last.as_ref().map(|(i, _)| RecentTurn {
                start: 0,
                asked_at: turn.filter(|t| t.start <= *i).and_then(|t| t.asked_at),
                answered: true,
            });
            let mut recent = Recent {
                session: session.to_owned(),
                seq: 0,
                more: false,
                turn: pinned,
                moments: last.into_iter().map(|(_, m)| m).collect(),
            };
            if self.detail.is_none() {
                // Compare the whole answer before shortening it. Keep
                // neither the full reply nor the request for a card.
                self.record = None;
                recent.keep_preview();
            }
            return Some(recent);
        }
        Some(Recent {
            session: session.to_owned(),
            seq: 0,
            more: !moments.is_empty() && self.record.as_ref().is_some_and(Record::more),
            turn,
            moments,
        })
    }
}

#[cfg(test)]
#[path = "recent_tests.rs"]
pub(super) mod tests;
