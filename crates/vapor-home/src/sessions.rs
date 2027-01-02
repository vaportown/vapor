// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The sessions, as a list that is always there.
//!
//! The list and tiles keep the same order independent of Rex tabs. Search
//! ranks matches across open and closed sessions. Closed history opens separately.

pub(crate) mod projects;
pub(crate) mod replies;
mod rows;
mod wide;

use crate::cursor::{Field, Typed};
use crate::find::Chapters;
use crate::fit::Token;
use crate::tiles;
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, From, Head, Key, Line, Part, Tap, Then, Tiles, Tone, Which,
};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use vapor_core::find::{CLOSED, Found, Query, SearchCache};
use vapor_core::session_path::{Destination, SessionPath};
use vapor_proto::home::{
    Chapter, Home, HomeReply, HomeRequest, Mission, MissionState, Place, Session, SessionSection,
    SessionState,
};

/// The sessions that run in another terminal. They start folded.
const OUTSIDE: &str = "outside";
/// The last row, which leads to the closed ones.
const GONE: &str = "closed";
/// The empty or loading row for closed history.
const NONE: &str = "none";

/// Something that can have the highlight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Item {
    /// The heading, while there is no row under it, or [`NONE`].
    #[default]
    Count,
    /// The name of a folded group, or the last row.
    Head(String),
    Session(String),
    /// A chapter of a session, by its number.
    Chapter(String, u32),
}

/// The sessions that the list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    Closed,
}

/// A row, and the item whose first row it is.
type Row = (Option<Item>, Line);

#[derive(Default)]
struct Listed<'a> {
    main: Vec<&'a Session>,
    outside: Vec<&'a Session>,
}

/// The terminal and the desktop read the same search. They never rescore
/// results, open extra subscriptions, or start a session by browsing.
#[cfg(feature = "desktop")]
pub struct DesktopList<'a> {
    pub(crate) rows: Vec<&'a Session>,
    pub(crate) total: usize,
    pub(crate) words: &'a str,
    pub(crate) query: &'a Query,
    pub(crate) chapters: Chapters<'a>,
    pub(crate) found: &'a HashMap<String, Found>,
    pub(crate) waiting: bool,
}

#[derive(Debug, Default)]
pub struct Sessions {
    projects: projects::Projects,
    order: crate::view::ListOrder,
    /// The search is there, and the list has the whole pane.
    open: bool,
    show: Show,
    outside_open: bool,
    /// Sessions that show their chapters.
    told: HashSet<String>,
    /// The highlight, and its place among the items, in case the item goes away.
    at: Item,
    index: usize,
    /// The first row in view, while there isn't room for all of them.
    top: usize,

    field: Field,
    query: Query,
    search: SearchCache,
    /// Where each session matches the search.
    found: HashMap<String, Found>,
    /// What the daemon found among the closed sessions, and for which words.
    closed: Vec<Session>,
    closed_chapters: Vec<Chapter>,
    closed_for: Option<String>,
    /// The last key or tap asked to reopen this session from Closed.
    reopening: Option<String>,
    /// What it was asked for last: [`Home::closed`] and the words.
    asked: Option<(u64, String)>,
    /// It was away then.
    unanswered: bool,
}

// ---- What there is ----

/// A mission lists its own sessions. The chat of an archived one is here, because the row that
/// leads to the archive goes with the last open mission.
pub(crate) fn own(home: &Home, session: &Session) -> bool {
    let archived = |mission: &Mission| {
        mission.state == MissionState::Archived && mission.chat.as_ref() == Some(&session.id)
    };
    session.mission.is_none()
        || session.state == SessionState::Closed && home.missions.iter().any(archived)
}

// [sessions.open] Finished answers stay in the list after their Rex panes close.
const fn in_main(session: &Session) -> bool {
    matches!(session.place, Place::Rex { .. }) || session.finished()
}

fn open_sessions(home: &Home) -> impl Iterator<Item = &Session> {
    home.sessions
        .iter()
        .filter(|s| own(home, s) && (in_main(s) || s.place == Place::Elsewhere))
}

pub(crate) fn has_open(home: &Home) -> bool {
    open_sessions(home).next().is_some()
}

/// The group that shows a session.
fn group(session: &Session) -> &str {
    match &session.place {
        Place::Rex { group, .. } => group,
        Place::Elsewhere | Place::Nowhere => "",
    }
}

pub(crate) fn path(session: &Session) -> SessionPath {
    SessionPath::new(
        session.finished(),
        session.cut_off,
        session.state == SessionState::Closed,
    )
}

/// What Enter does with a session.
fn does(session: &Session) -> &'static str {
    match path(session).enter() {
        Some(Destination::Answer) => "read answer",
        Some(Destination::Continue) => "go on",
        Some(Destination::Reopen) => "open again",
        Some(Destination::Details) => "details",
        None => "unavailable",
    }
}

pub(crate) fn readable(session: &Session) -> bool {
    matches!(
        path(session).enter(),
        Some(Destination::Answer | Destination::Details)
    )
}

/// Read a live session or finished answer in place. Closed sessions keep the recovery path.
pub(crate) fn open(home: &Home, id: &str) -> Did {
    // A closed search hit can live only in the Sessions part.
    let route = home
        .session(id)
        .map_or_else(|| SessionPath::new(false, false, true), path);
    match route.enter() {
        None => Did::Pass,
        Some(Destination::Answer | Destination::Details) => Did::And(Then::Detail(id.into())),
        Some(Destination::Continue | Destination::Reopen) => {
            Did::And(Then::Ask(HomeRequest::Open {
                session: id.into(),
                from: None,
                need: None,
            }))
        }
    }
}

impl Sessions {
    fn searches(&self) -> bool {
        !self.query.is_empty()
    }

    fn has_history(&self, home: &Home) -> bool {
        self.show == Show::All
            && !self.searches()
            && (home.recently_closed > 0 || self.open && self.answered() && !self.closed.is_empty())
    }

    fn shows(&self, session: &Session) -> bool {
        (self.show == Show::All || session.state == SessionState::Closed)
            && (!self.searches() || self.found.contains_key(&session.id))
    }

    fn all<'a>(&'a self, home: &'a Home) -> impl Iterator<Item = &'a Session> {
        let sessions = home.sessions.iter().chain(&self.closed);
        sessions.filter(move |session| own(home, session))
    }

    fn chapters<'a>(&'a self, home: &'a Home) -> Chapters<'a> {
        Chapters::of(home.chapters.iter().chain(&self.closed_chapters))
    }

    fn has_chapters(&self, id: &str, home: &Home) -> bool {
        let mut all = home.chapters.iter().chain(&self.closed_chapters);
        all.any(|chapter| chapter.session == id)
    }

    fn inline(&self, id: &str, home: &Home, cx: &Cx) -> bool {
        cx.beside.is_none() && !cx.tiles && home.session(id).is_some()
    }

    fn listed<'a>(&'a self, home: &'a Home) -> Listed<'a> {
        let mut list = Listed::default();
        for session in self.all(home).filter(|s| self.shows(s)) {
            if self.searches() || self.show == Show::Closed || in_main(session) {
                list.main.push(session);
            } else if session.place == Place::Elsewhere {
                list.outside.push(session);
            }
        }
        if self.searches() || self.show == Show::Closed {
            // Only a search and closed history use recency.
            list.main
                .sort_by_key(|s| (self.found.get(&s.id).map(Found::rank), Reverse(s.updated)));
        } else {
            for group in [&mut list.main, &mut list.outside] {
                if self.order.is_empty() {
                    group.sort_by_cached_key(|s| s.list_key());
                } else {
                    group.sort_by_cached_key(|s| {
                        self.order.key(&s.id, s.state == SessionState::NeedsYou)
                    });
                }
            }
        }
        list
    }

    fn first(&self, home: &Home) -> Option<Item> {
        self.listed(home)
            .main
            .first()
            .map(|s| Item::Session(s.id.clone()))
    }

    /// The daemon has answered for the words in the field.
    fn answered(&self) -> bool {
        self.closed_for.as_deref() == Some(self.field.text().trim())
    }
}

// ---- The heading and the last row of the screen ----

impl Sessions {
    fn counts(&self, home: &Home) -> Vec<Token> {
        if self.show == Show::Closed {
            return vec![Token::new(Tone::Dim, "Closed").gap(" · ")];
        }
        let (mut needs, mut done, mut idle, mut landing, mut working) = (0, 0, 0, 0, 0);
        let mut active = false;
        for session in home.sessions.iter().filter(|s| own(home, s) && in_main(s)) {
            match session.section() {
                SessionSection::NeedsYou => needs += 1,
                SessionSection::Done => done += 1,
                SessionSection::Idle => idle += 1,
                SessionSection::Landing => landing += 1,
                SessionSection::Working => {
                    working += 1;
                    active |= session.state == SessionState::Working;
                }
                SessionSection::Closed => {}
            }
        }
        let mut tokens = Vec::new();
        let mut compact = String::new();
        let request = if needs == 1 { "needs you" } else { "need you" };
        let working_tone = if active { Tone::Working } else { Tone::Dim };
        for (count, word, mark, tone) in [
            (needs, request, "!", Tone::Caution),
            (done, "done", "✓", Tone::Good),
            (idle, "idle", "○", Tone::Dim),
            (landing, "landing", "↗", Tone::Working),
            (working, "working", "●", working_tone),
        ] {
            if count == 0 {
                continue;
            }
            let short = format!("{mark}{count}");
            compact.push_str(&short);
            let mut token = Token::new(tone, format!("{count} {word}"));
            if word == "working" {
                token = token.or(2, format!("{count} work"));
            }
            let rank = if word == request { 3 } else { 4 };
            tokens.push(token.or(rank, short).or(5, ""));
        }
        // A phone can have all five counts and no room between them.
        if !compact.is_empty() {
            tokens.push(Token::none().or(5, compact).gap(" "));
        }
        tokens
    }

    /// What a search found, such as `2 open · 1 closed`.
    fn results(&self, home: &Home) -> String {
        if self.found.is_empty() && self.answered() {
            return "nothing found".into();
        }
        let shown = self.all(home).filter(|session| self.shows(session));
        let (mut closed, mut open, mut done) = (0, 0, 0);
        for session in shown {
            if session.finished() {
                done += 1;
            } else if session.state == SessionState::Closed {
                closed += 1;
            } else {
                open += 1;
            }
        }
        // The daemon sends no more than this, so there may be others.
        let more = if closed >= CLOSED { "+" } else { "" };
        if self.show == Show::Closed {
            return format!("{closed}{more} closed");
        }
        [
            (open > 0 || done == 0 && closed == 0).then(|| format!("{open} open")),
            (done > 0).then(|| format!("{done} done")),
            (closed > 0).then(|| format!("{closed}{more} closed")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

// ---- What the person does ----

impl Sessions {
    fn go(&mut self, to: usize, items: &[Item]) {
        self.index = to.min(items.len().saturating_sub(1));
        self.at = items.get(self.index).cloned().unwrap_or_default();
    }

    /// Finds the highlighted item again. When it is gone, the highlight goes to what took its
    /// place after a change of the daemon's, and to the first session after a key. In a wide
    /// pane only the loop knows what stands there, so it does this.
    fn settle(&mut self, by_key: bool, home: &Home, cx: &Cx) {
        if cx.tiles {
            // Until the loop finds another tile, Enter must have nothing to open.
            if !self.stands(home) {
                self.at = Item::Count;
            }
            return;
        }
        let items = self.items(home, cx);
        let is_session = |item: &Item| matches!(item, Item::Session(_));
        let here = items.iter().position(|item| *item == self.at);
        let first = if by_key && here.is_none() {
            items.iter().position(is_session)
        } else {
            None
        };
        let to =
            vapor_core::presentation::session_focus(by_key, here, first, self.index, items.len());
        self.go(to, &items);
    }

    /// The rows in view follow the highlight. The whole list scrolls by itself.
    fn follow(&mut self, home: &Home, cx: &Cx) {
        if !self.open && !cx.tiles {
            let room = usize::from(cx.room.unwrap_or_default());
            self.top = rows::top(&self.places(home, cx), room, self.top);
        }
    }

    /// Whether there is a tile for what has the highlight.
    fn stands(&self, home: &Home) -> bool {
        let list = self.listed(home);
        match &self.at {
            Item::Count => true,
            Item::Head(head) if head == GONE => self.has_history(home),
            Item::Head(_) => !list.outside.is_empty(),
            Item::Session(id) | Item::Chapter(id, _) => {
                list.main.iter().chain(&list.outside).any(|s| s.id == *id)
            }
        }
    }

    /// Searches every session again.
    fn look(&mut self, home: &Home) {
        let query = Query::new(self.field.text());
        let mut found = HashMap::new();
        if !query.is_empty() {
            let mut cache = std::mem::take(&mut self.search);
            let chapters = self.chapters(home);
            let all: Vec<_> = self.all(home).collect();
            let hits = chapters.search(&mut cache, &query, &all);
            found.extend(
                all.into_iter()
                    .zip(hits)
                    .filter_map(|(s, hit)| Some((s.id.clone(), hit?))),
            );
            self.search = cache;
        } else {
            self.search = SearchCache::default();
        }
        (self.query, self.found) = (query, found);
    }

    /// The person changed the search.
    fn typed(&mut self, home: &Home, cx: &Cx) {
        self.look(home);
        self.best(home, cx);
    }

    /// The best match of a search gets the highlight.
    fn best(&mut self, home: &Home, cx: &Cx) {
        if self.searches() {
            self.at = self.first(home).unwrap_or_default();
            // Search results have no group headings. The first match is
            // always item zero, even when its chapters are open.
            if matches!(self.at, Item::Session(_)) {
                self.index = 0;
                return;
            }
        }
        self.settle(true, home, cx);
    }

    /// Opens the whole list with its search.
    fn start(&mut self, home: &Home, cx: &Cx) {
        if home.recently_closed > 0 && !has_open(home) {
            self.show = Show::Closed;
        }
        self.open = true;
        self.field = Field::one_line();
        self.settle(true, home, cx);
    }

    /// Ends the search. The highlight stays on its session.
    fn close(&mut self, home: &Home, cx: &Cx) {
        self.open = false;
        self.show = Show::All;
        self.told.clear();
        self.field.take();
        (self.query, self.found, self.search) = Default::default();
        if let Item::Chapter(id, _) = &self.at {
            self.at = Item::Session(id.clone());
        }
        self.settle(true, home, cx);
    }

    fn show(&mut self, show: Show, home: &Home, cx: &Cx) {
        self.show = show;
        self.settle(true, home, cx);
    }

    fn press_head(&mut self, head: &str, home: &Home, cx: &Cx) {
        match head {
            GONE => {
                self.at = Item::Count;
                self.show(Show::Closed, home, cx);
            }
            OUTSIDE => {
                self.outside_open = !self.outside_open;
                self.at = if self.outside_open {
                    self.listed(home)
                        .outside
                        .first()
                        .map_or(Item::Count, |s| Item::Session(s.id.clone()))
                } else {
                    Item::Head(OUTSIDE.into())
                };
                self.settle(true, home, cx);
            }
            _ => {}
        }
    }

    /// Esc takes back one thing at a time: the search, the chapters, and closed history.
    /// Without any of them, the next part gets it.
    fn back(&mut self, home: &Home, cx: &Cx) -> bool {
        if self.open && self.field.is_empty() {
            self.close(home, cx);
        } else if self.open {
            self.field.take();
            self.typed(home, cx);
        } else if !self.told.is_empty() {
            self.told.clear();
            if let Item::Chapter(id, _) = &self.at {
                self.at = Item::Session(id.clone());
            }
            self.settle(true, home, cx);
        } else if self.show != Show::All {
            self.show(Show::All, home, cx);
        } else {
            return false;
        }
        true
    }

    /// Another screen can reopen the last session too. Only leave the
    /// empty search when the person asked to reopen it here.
    fn note_open(&mut self, did: &Did) {
        self.reopening = None;
        if self.show == Show::Closed
            && self.field.is_empty()
            && let Did::And(Then::Ask(HomeRequest::Open { session, .. })) = did
        {
            self.reopening = Some(session.clone());
        }
    }

    fn press(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if cx.tiles {
            return self.press_wide(key, home, cx);
        }
        let plain = key == Key::plain(key.code);
        let find = key.code == Code::Char('f') && key.ctrl && !key.alt;
        // Among the other parts, letters belong to the prompt.
        if find || !self.open && plain && key.code == Code::Char('/') {
            if !self.open {
                self.start(home, cx);
            }
            return Did::Done;
        }
        // Editing the search needs no rows from the previous results.
        if !plain || matches!(key.code, Code::Char(_) | Code::Backspace | Code::Delete) {
            return self.write(key, home, cx);
        }
        let items = self.items(home, cx);
        // The pane may have been a wide one, where the highlight has no number, and could be on
        // a session that the list doesn't show.
        self.go(
            items.iter().position(|item| *item == self.at).unwrap_or(0),
            &items,
        );
        // In the whole list, most sessions take two rows.
        let page = usize::from(cx.rows / 2).max(1);
        match (key.code, self.at.clone()) {
            (Code::Up, _) if self.index == 0 => return Did::Pass,
            (Code::Down, _) if self.index + 1 >= items.len() => return Did::Pass,
            (Code::Up, _) => self.go(self.index - 1, &items),
            (Code::Down, _) => self.go(self.index + 1, &items),
            (Code::PageUp, _) if self.open => self.go(self.index.saturating_sub(page), &items),
            (Code::PageDown, _) if self.open => self.go(self.index + page, &items),
            // Once there are words, both go to the ends of those.
            (Code::Home, _) if self.open && self.field.is_empty() => self.go(0, &items),
            (Code::End, _) if self.open && self.field.is_empty() => self.go(usize::MAX, &items),
            (Code::Esc, _) => {
                if !self.back(home, cx) {
                    return Did::Pass;
                }
            }
            (Code::Enter, Item::Session(id) | Item::Chapter(id, _)) => return open(home, &id),
            (Code::Enter | Code::Right, Item::Head(head)) => self.press_head(&head, home, cx),
            (Code::Enter, Item::Count) if self.show != Show::All => {
                self.show(Show::All, home, cx);
            }
            (Code::Enter, Item::Count) if !self.open => self.start(home, cx),
            (Code::Right, Item::Session(id)) => {
                if !self.has_chapters(&id, home) && !self.inline(&id, home, cx) {
                    return Did::And(Then::Say("This session has no chapters so far.".into()));
                }
                self.told.insert(id);
            }
            (Code::Left, Item::Session(id)) if !self.told.contains(&id) => {
                if self.outside_open
                    && !self.searches()
                    && home
                        .session(&id)
                        .is_some_and(|s| s.place == Place::Elsewhere)
                {
                    self.press_head(OUTSIDE, home, cx);
                }
            }
            (Code::Left, Item::Session(id) | Item::Chapter(id, _)) => {
                self.told.remove(&id);
                self.at = Item::Session(id);
                self.settle(true, home, cx);
            }
            (Code::Enter | Code::Left | Code::Right, _) => {}
            _ => return self.write(key, home, cx),
        }
        Did::Done
    }

    /// Opens the chapters of a session, or closes them, after a tap. The preview can be about a
    /// session in a folded group.
    fn turn_chapters(&mut self, id: &str, home: &Home) {
        self.at = Item::Session(id.into());
        if self.told.remove(id) {
            return;
        }
        self.told.insert(id.into());
        if !self.searches()
            && home
                .session(id)
                .is_some_and(|s| s.place == Place::Elsewhere)
        {
            self.outside_open = true;
        }
    }

    /// Gives a key to the search field.
    fn write(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if !self.open {
            return Did::Pass;
        }
        match self.field.key(key, cx) {
            Typed::Pass => return Did::Pass,
            Typed::Moved => {}
            Typed::Changed => self.typed(home, cx),
        }
        Did::Done
    }
}

impl Part for Sessions {
    #[cfg(feature = "desktop")]
    fn desktop_sessions<'a>(&'a self, home: &'a Home) -> Option<DesktopList<'a>> {
        let list = self.listed(home);
        let rows: Vec<_> = list.main.into_iter().chain(list.outside).collect();
        let total = if self.searches() {
            self.all(home).count()
        } else {
            rows.len()
        };
        Some(DesktopList {
            rows,
            total,
            words: self.field.text(),
            query: &self.query,
            chapters: self.chapters(home),
            found: &self.found,
            waiting: self.searches() && !self.answered() && !self.unanswered,
        })
    }

    #[cfg(feature = "desktop")]
    fn desktop_search(&mut self, words: &str, home: &Home, cx: &Cx) -> bool {
        if words.is_empty() {
            self.close(home, cx);
            return true;
        }
        if !self.open {
            self.start(home, cx);
        }
        if !self.field.set(words) {
            return false;
        }
        self.show = Show::All;
        self.typed(home, cx);
        true
    }

    fn head(&self, home: &Home, _cx: &Cx) -> Option<Head> {
        if !self.open && !has_open(home) && home.recently_closed == 0 {
            return None;
        }
        let left = if self.searches() {
            vec![Token::new(Tone::Dim, self.results(home))]
        } else {
            self.counts(home)
        };
        let mut head = Head::of(Which::Sessions).left(left).tap("list");
        if self.show == Show::Closed {
            head = head.right(vec![
                Token::new(Tone::Dim, "Esc back").or(1, "←").tap("back"),
            ]);
        } else if !self.open {
            head = head.right(vec![
                Token::new(Tone::Dim, "F6 Replies")
                    .or(2, "Replies")
                    .or(8, "F6")
                    .tap("replies"),
                Token::new(Tone::Dim, "/ find").or(1, "").tap("find"),
            ]);
        }
        Some(head)
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut rows = self.rows(home, cx);
        if !self.open {
            rows = rows::window(rows, usize::from(cx.room.unwrap_or_default()), self.top);
        }
        rows.into_iter().map(|(_, line)| line).collect()
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        let enter = |does: &str| vec![Token::new(Tone::Dim, format!("Enter {does}")).or(9, "↵")];
        // Everything else gives way before a cell of these words does.
        let whole = |tone, words: &str| {
            let room = usize::from(cx.width).saturating_sub(3);
            Token::title(tone, words, words.width().min(room))
        };
        let (left, right) = match &self.at {
            Item::Session(id) => {
                let Some(session) = self.all(home).find(|session| session.id == *id) else {
                    return Foot::default();
                };
                let mut left = tiles::in_full(session, home, cx);
                // Its row may have only the start of the title, and no preview has all of it.
                if cx.beside.is_none() && session.title.width() > self.keeps(cx) {
                    left.insert(0, whole(Tone::Text, &session.title));
                }
                (left, enter(does(session)))
            }
            Item::Chapter(id, number) => {
                let chapters = home.chapters.iter().chain(&self.closed_chapters);
                let mut chapters = chapters.filter(|c| c.session == *id && c.number == *number);
                // A narrow row has only the title.
                let words = chapters
                    .next()
                    .map(|c| match &*c.summary {
                        "" => c.title.clone(),
                        summary => tiles::plain(summary),
                    })
                    .unwrap_or_default();
                (
                    vec![whole(Tone::Dim, &words)],
                    enter(home.session(id).map_or("open again", does)),
                )
            }
            Item::Head(head) if head == GONE => {
                (vec![whole(Tone::Dim, "Closed sessions")], enter("show"))
            }
            Item::Head(_) => (Vec::new(), enter("unfold")),
            Item::Count => (Vec::new(), enter("show them all")),
        };
        Foot { left, right }
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let did = self.press(key, home, cx);
        self.note_open(&did);
        self.follow(home, cx);
        did
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        self.tap_at(tap, 0, home, cx)
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        let mut did = Did::Done;
        match tap.0.split_once(' ').unwrap_or((&tap.0, "")) {
            ("list" | "find", _) if self.open => {}
            ("list" | "find", _) => self.start(home, cx),
            ("back", _) => {
                self.back(home, cx);
            }
            ("head", head) => self.press_head(head, home, cx),
            ("chapters", id) if self.has_chapters(id, home) || self.inline(id, home, cx) => {
                self.turn_chapters(id, home)
            }
            ("open" | "chapters", id) => {
                self.at = Item::Session(id.into());
                did = open(home, id);
            }
            _ => {
                self.field.tap(tap, cell, cx);
            }
        }
        self.settle(true, home, cx);
        self.note_open(&did);
        self.follow(home, cx);
        did
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        if !self.open {
            return Did::Pass;
        }
        self.reopening = None;
        self.field.paste(text);
        self.typed(home, cx);
        Did::Done
    }

    fn has_input(&self, _home: &Home, _cx: &Cx) -> bool {
        self.open
    }

    fn focus_input(&mut self, _home: &Home, cx: &Cx) -> bool {
        if !self.open {
            return false;
        }
        self.field.tap_beside(cx);
        true
    }

    fn field(&mut self) -> Option<&mut Field> {
        self.open.then_some(&mut self.field)
    }

    /// The highlight goes on from the part above or below. In a wide pane the loop leads it.
    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        if !cx.tiles {
            match (self.open, from) {
                // Opening search can replace the grid with a list. Remember
                // the highlighted session before a request moves it.
                (true, _) | (_, From::Tab) => self.settle(true, home, cx),
                (_, From::Above) => self.go(0, &self.items(home, cx)),
                (_, From::Below) => self.go(usize::MAX, &self.items(home, cx)),
            }
            self.follow(home, cx);
        }
    }

    fn open(&self) -> bool {
        self.open
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        // A search or Closed can hide the entire list while work continues.
        self.order
            .update(open_sessions(home).collect(), |s| &s.id, Session::list_key);
        // One that was opened again isn't closed, also before the daemon says so.
        let open: HashSet<_> = home.sessions.iter().map(|session| &*session.id).collect();
        self.closed.retain(|session| !open.contains(&*session.id));
        self.closed_chapters
            .retain(|chapter| !open.contains(&*chapter.session));
        // The feed can show the session before or after the reply to Open.
        let reopened = self.reopening.take_if(|id| open.contains(id.as_str()));
        if reopened.is_some() && !self.all(home).any(|s| s.state == SessionState::Closed) {
            self.close(home, cx);
        }
        if std::mem::take(&mut self.unanswered) {
            self.asked = None;
        }
        if self.open {
            self.look(home);
        }
        self.settle(false, home, cx);
        self.follow(home, cx);
    }

    /// The closed sessions that fit the search, once for the same words, and again when others
    /// could fit.
    fn wants(&mut self, home: &Home, _cx: &Cx) -> Option<HomeRequest> {
        let words = self.field.text().trim().to_owned();
        let ask = Some((home.closed, words.clone()));
        let shows = self.open || self.show == Show::Closed;
        if !shows || self.asked == ask {
            return None;
        }
        self.asked = ask;
        Some(HomeRequest::FindClosed { words })
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        match (to, reply) {
            (HomeRequest::FindClosed { words }, HomeReply::Found { sessions, chapters }) => {
                let was_best = self.first(home).is_none_or(|first| first == self.at);
                (self.closed, self.closed_chapters) = (sessions, chapters);
                self.closed_for = Some(words.clone());
                self.changed(home, cx);
                // There may be a better match now. The highlight stays where a person put it.
                if was_best {
                    self.best(home, cx);
                }
                Did::Done
            }
            // Nobody pressed a key for this one. It is asked again once the daemon is back.
            (HomeRequest::FindClosed { .. }, HomeReply::Refused { .. }) => {
                self.unanswered = true;
                Did::Done
            }
            (_, HomeReply::Refused { say, .. }) => {
                if let HomeRequest::Open { session, .. } = to {
                    self.reopening.take_if(|id| id == session);
                }
                Did::And(Then::Say(say))
            }
            _ => Did::Done,
        }
    }

    fn preview_head(&self, key: &str, home: &Home, cx: &Cx) -> Option<Head> {
        Some(tiles::heading(self.session_of(key, home)?, home, cx))
    }

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        self.more(key, home, cx)
    }

    fn looks_at(&self, key: &str, home: &Home) -> Vec<String> {
        let session = self.session_of(key, home);
        session.map(|s| s.id.clone()).into_iter().collect()
    }

    fn expanded(&self, key: &str) -> bool {
        self.told.contains(key)
    }

    fn closed_session(&self, key: &str) -> Option<&Session> {
        self.closed.iter().find(|session| session.id == key)
    }

    fn tiles(&self, home: &Home, cx: &Cx) -> Tiles {
        self.wall(home, cx)
    }

    fn tile(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        self.one(key, home, cx)
    }

    fn go_to(&mut self, key: &str, _home: &Home, _cx: &Cx) {
        self.stand_at(key);
    }

    fn save(&self) -> Value {
        json!({ "turned": self.outside_open.then_some(OUTSIDE).as_slice() })
    }

    fn restore(&mut self, saved: Value) {
        // Only Outside Rex can be expanded. Ignore saved sorts and Rex group folds.
        self.outside_open = saved["turned"]
            .as_array()
            .is_some_and(|heads| heads.iter().any(|head| head == OUTSIDE));
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
