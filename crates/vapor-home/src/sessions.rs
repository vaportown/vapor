// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sessions, as a list that is always there.
//!
//! It follows Rex: its groups, its tabs, and its order. The heading counts the sessions, and
//! its counts are the filter. [`rows`] makes the rows, as many as there is room for. The search
//! opens the whole list. In a wide pane the sessions stand in columns of their own. See
//! [`wide`].

pub(crate) mod projects;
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
use std::collections::{BTreeSet, HashMap, HashSet};
use vapor_core::find::{CLOSED, Found, Query};
use vapor_proto::home::{
    Chapter, Home, HomeReply, HomeRequest, Mission, MissionState, Place, Session, SessionState,
};

/// The sessions that run in another terminal. They start folded.
const OUTSIDE: &str = "outside";
/// The last row, which leads to the closed ones.
const GONE: &str = "closed";
/// The row that says that the filter shows nothing.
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
    View(String),
    /// A chapter of a session, by its number.
    Chapter(String, u32),
}

/// The sessions that the list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    Working,
    Done,
    Closed,
}

/// A row, and the item whose first row it is.
type Row = (Option<Item>, Line);

/// The sessions under one heading. A list without groups has one without a heading.
struct Section<'a> {
    head: String,
    name: &'a str,
    sessions: Vec<&'a Session>,
}

#[derive(Debug, Default)]
pub struct Sessions {
    projects: projects::Projects,
    /// The search is there, and the list has the whole pane.
    open: bool,
    show: Show,
    /// Sorted by the last update, and not as Rex shows them.
    by_time: bool,
    /// Headings that the person folded or unfolded.
    turned: BTreeSet<String>,
    /// Sessions that show their chapters.
    told: HashSet<String>,
    /// The highlight, and its place among the items, in case the item goes away.
    at: Item,
    index: usize,
    /// The first row in view, while there isn't room for all of them.
    top: usize,

    field: Field,
    query: Query,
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
fn own(home: &Home, session: &Session) -> bool {
    let archived = |mission: &Mission| {
        mission.state == MissionState::Archived && mission.chat.as_ref() == Some(&session.id)
    };
    session.mission.is_none()
        || session.state == SessionState::Closed && home.missions.iter().any(archived)
}

const fn in_rex(session: &Session) -> bool {
    matches!(session.place, Place::Rex { .. })
}

/// The prompt can be idle while Vapor checks the turn. A decision that
/// hands it back to the person stays in Done, with its own sign.
fn unfinished(session: &Session) -> bool {
    session.state.counts_as_working()
        || session.state == SessionState::Done
            && session.turn_end == Some(vapor_proto::home::TurnEnd::Checking)
}

/// How many are working, and how many are done.
fn tally<'a>(sessions: impl Iterator<Item = &'a Session>) -> (usize, usize) {
    let (mut working, mut done) = (0, 0);
    for session in sessions {
        if unfinished(session) {
            working += 1;
        } else {
            done += 1;
        }
    }
    (working, done)
}

fn open_in_rex(home: &Home) -> impl Iterator<Item = &Session> {
    let sessions = home.sessions.iter();
    sessions.filter(move |session| own(home, session) && in_rex(session))
}

fn has_open(home: &Home) -> bool {
    home.sessions
        .iter()
        .any(|s| own(home, s) && s.place != Place::Nowhere)
}

/// The group that shows a session.
fn group(session: &Session) -> &str {
    match &session.place {
        Place::Rex { group, .. } => group,
        Place::Elsewhere | Place::Nowhere => "",
    }
}

fn group_name<'a>(home: &'a Home, session: &Session) -> &'a str {
    let id = group(session);
    let group = home.groups.iter().find(|group| group.id == id);
    group.map_or("Rex", |group| &group.name)
}

/// Where Rex shows a session: its group, and then its place there.
fn place<'a>(home: &Home, session: &'a Session) -> (usize, u32, &'a str, &'a str) {
    let id = group(session);
    let group = home.groups.iter().position(|group| group.id == id);
    let (order, tab) = match &session.place {
        Place::Rex { order, tab, .. } => (*order, tab.as_str()),
        _ => (u32::MAX, ""),
    };
    (group.unwrap_or(usize::MAX), order, tab, &session.id)
}

/// What Enter does with a session.
const fn does(session: &Session) -> &'static str {
    match (session.cut_off, session.state) {
        (true, _) => "go on",
        (_, SessionState::Closed) => "open again",
        _ => "details",
    }
}

/// The key of the group that a session stands in.
fn around(sections: &[Section], id: &str) -> Option<String> {
    let has = |section: &&Section| section.sessions.iter().any(|session| session.id == id);
    sections
        .iter()
        .find(has)
        .map(|section| section.head.clone())
}

pub(crate) fn attachment<'a>(home: &'a Home, id: &str) -> Option<&'a vapor_proto::views::Card> {
    home.views
        .iter()
        .find(|c| matches!(&c.subject,vapor_proto::views::Subject::Session(name) if name==id))
}

fn open_view(id: String) -> Did {
    Did::And(Then::View(vapor_proto::views::Subject::Session(id)))
}

pub(crate) fn readable(session: &Session) -> bool {
    session.state != SessionState::Closed && !session.cut_off
}

/// Read a live session in place. Closed sessions keep the recovery path.
fn open(home: &Home, id: &str) -> Did {
    match home.session(id) {
        Some(session) if readable(session) => Did::And(Then::Detail(id.into())),
        _ => Did::And(Then::Ask(HomeRequest::Open {
            session: id.into(),
            from: None,
        })),
    }
}

impl Sessions {
    fn searches(&self) -> bool {
        !self.query.is_empty()
    }

    /// A search and a filter reach everything, whatever is folded.
    fn can_fold(&self) -> bool {
        !self.searches() && self.show == Show::All
    }

    fn folded(&self, head: &str) -> bool {
        self.can_fold() && (head == OUTSIDE) != self.turned.contains(head)
    }

    fn shows(&self, session: &Session) -> bool {
        let fits = match self.show {
            Show::All => true,
            Show::Working => unfinished(session),
            Show::Done => session.state == SessionState::Done && !unfinished(session),
            Show::Closed => session.state == SessionState::Closed,
        };
        fits && (!self.searches() || self.found.contains_key(&session.id))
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

    /// The best match first, and then the newest.
    fn sort(&self, sessions: &mut [&Session]) {
        sessions.sort_by_key(|session| {
            let rank = self.found.get(&session.id).map(Found::rank);
            (rank, Reverse(session.updated))
        });
    }

    fn sections<'a>(&'a self, home: &'a Home) -> Vec<Section<'a>> {
        let shown = self.all(home).filter(|session| self.shows(session));
        if self.searches() {
            // The best match comes first, wherever its session is.
            let mut sessions: Vec<_> = shown.collect();
            self.sort(&mut sessions);
            let found = (!sessions.is_empty()).then_some(Section {
                head: String::new(),
                name: "",
                sessions,
            });
            return found.into_iter().collect();
        }
        let (mut inside, mut outside, mut closed) = (Vec::new(), Vec::new(), Vec::new());
        for session in shown {
            match session.place {
                Place::Rex { .. } => inside.push(session),
                Place::Elsewhere => outside.push(session),
                // The last row leads to these.
                Place::Nowhere if self.show == Show::Closed => closed.push(session),
                Place::Nowhere => {}
            }
        }
        if self.by_time {
            self.sort(&mut inside);
        } else {
            inside.sort_by_cached_key(|&session| place(home, session));
        }
        // Each key asks for the sections, so this makes one text for each group and none for
        // each session.
        let mut sections: Vec<Section> = Vec::new();
        for session in inside {
            let same = |section: &&mut Section| {
                self.by_time || group(section.sessions[0]) == group(session)
            };
            match sections.iter_mut().find(same) {
                Some(section) => section.sessions.push(session),
                None => {
                    let (head, name) = if self.by_time {
                        (String::new(), "")
                    } else {
                        (format!("in {}", group(session)), group_name(home, session))
                    };
                    sections.push(Section {
                        head,
                        name,
                        sessions: vec![session],
                    });
                }
            }
        }
        for (head, name, mut sessions) in [(OUTSIDE, "Outside Rex", outside), ("", "", closed)] {
            if !sessions.is_empty() {
                self.sort(&mut sessions);
                sections.push(Section {
                    head: head.into(),
                    name,
                    sessions,
                });
            }
        }
        sections
    }

    /// The first session that is shown. In a search, it is the best match.
    fn first(&self, home: &Home) -> Option<Item> {
        let sections = self.sections(home).into_iter();
        let mut sessions = sections.flat_map(|section| section.sessions);
        sessions.next().map(|first| Item::Session(first.id.clone()))
    }

    /// The daemon has answered for the words in the field.
    fn answered(&self) -> bool {
        self.closed_for.as_deref() == Some(self.field.text().trim())
    }
}

// ---- The heading and the last row of the screen ----

impl Sessions {
    /// The counts. They are the filter, too: with one on, it stands on a pill among the others,
    /// and no word moves. So the filter needs no row of its own.
    fn counts(&self, home: &Home) -> Vec<Token> {
        let (working, done) = tally(open_in_rex(home));
        let on = self.show != Show::All;
        let choices = [
            (Show::Working, working > 0, format!("{working} working")),
            (Show::Done, done > 0, format!("{done} done")),
            (Show::Closed, on, "closed".to_owned()),
            (Show::All, on, "all".to_owned()),
        ];
        let mut tokens = Vec::new();
        let mut after = false;
        for (show, shown, words) in choices {
            let here = on && show == self.show;
            if !shown && !here {
                continue;
            }
            // The space at each end of a pill takes the place of one beside it.
            let pill = |words: &str| match here {
                true => format!(" {words} "),
                false => words.to_owned(),
            };
            let gap = match (here, after) {
                (true, _) => " ·",
                (_, true) => "· ",
                _ => " · ",
            };
            let tone = if here {
                Tone::On
            } else if show == Show::Working
                && open_in_rex(home).any(|s| s.state == SessionState::Working)
            {
                Tone::Flow
            } else {
                Tone::Dim
            };
            let mut token = Token::new(tone, pill(&words));
            if show == Show::Working {
                token = token.or(3, pill(&format!("{working} work")));
            }
            if on && !here {
                token = token.or(if show == Show::All { 1 } else { 6 }, "");
            }
            let to = if here { Show::All } else { show };
            tokens.push(token.gap(gap).tap(format!("show {}", to as usize)));
            after = here;
        }
        tokens
    }

    /// What a search found, such as `2 open · 1 closed`.
    fn results(&self, home: &Home) -> String {
        if self.found.is_empty() && self.answered() {
            return "nothing found".into();
        }
        let shown = self.all(home).filter(|session| self.shows(session));
        let (closed, open): (Vec<_>, Vec<_>) =
            shown.partition(|session| session.state == SessionState::Closed);
        let (closed, open) = (closed.len(), open.len());
        // The daemon sends no more than this, so there may be others.
        let more = if closed >= CLOSED { "+" } else { "" };
        match self.show {
            Show::Closed => format!("{closed}{more} closed"),
            Show::Working => format!("{open} working"),
            Show::Done => format!("{open} done"),
            Show::All if closed == 0 => format!("{open} open"),
            Show::All if open == 0 => format!("{closed}{more} closed"),
            Show::All => format!("{open} open · {closed}{more} closed"),
        }
    }

    /// The order and the search. A search has an order of its own.
    fn order(&self) -> Vec<Token> {
        let (long, short) = match self.by_time {
            true => ("newest first", "newest"),
            false => ("Rex order", "Rex"),
        };
        // The counts say what the filter does, so they keep their words before these do.
        let filters = self.show != Show::All;
        let (order_goes, find_goes) = if filters { (2, 2) } else { (4, 5) };
        let order = Token::new(Tone::Dim, long)
            .or(1, short)
            .or(order_goes, "")
            .tap("sort");
        let find = Token::new(Tone::Dim, "/ find")
            .or(find_goes, "")
            .tap("find");
        match (self.open, self.searches()) {
            (_, true) => Vec::new(),
            (true, _) => vec![order],
            _ => vec![order, find],
        }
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
        let to = match items.iter().position(|item| *item == self.at) {
            Some(here) => here,
            None if by_key => items.iter().position(is_session).unwrap_or_default(),
            None => self.index,
        };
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
        let sections = self.sections(home);
        let mut sessions = sections.iter().flat_map(|section| &section.sessions);
        match &self.at {
            Item::Count => true,
            Item::Head(head) if head == GONE => self.can_fold() && home.recently_closed > 0,
            Item::Head(head) => sections.iter().any(|section| section.head == *head),
            Item::Session(id) | Item::View(id) | Item::Chapter(id, _) => {
                sessions.any(|session| session.id == *id)
            }
        }
    }

    /// Searches every session again.
    fn look(&mut self, home: &Home) {
        let query = Query::new(self.field.text());
        let mut found = HashMap::new();
        if !query.is_empty() {
            let chapters = self.chapters(home);
            let all = self.all(home);
            found.extend(all.filter_map(|s| Some((s.id.clone(), chapters.find(&query, s)?))));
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
        (self.query, self.found) = Default::default();
        if let Item::Chapter(id, _) | Item::View(id) = &self.at {
            self.at = Item::Session(id.clone());
        }
        self.settle(true, home, cx);
    }

    /// The next filter that shows something.
    fn next(&self, home: &Home) -> Show {
        let (working, done) = tally(open_in_rex(home));
        let mut all = self.all(home);
        let closed = home.recently_closed > 0 || all.any(|s| s.state == SessionState::Closed);
        let shows = [
            (Show::Working, working > 0),
            (Show::Done, done > 0),
            (Show::Closed, closed),
        ];
        let mut rest = shows.into_iter().skip(self.show as usize);
        let next = rest.find(|(_, any)| *any);
        next.map_or(Show::All, |(show, _)| show)
    }

    /// Shows only some of the sessions, in the same place.
    fn filter(&mut self, show: Show, home: &Home, cx: &Cx) {
        self.show = show;
        self.settle(true, home, cx);
    }

    /// Folds or unfolds a group. The last row leads to the closed sessions.
    fn press_head(&mut self, head: &str, home: &Home, cx: &Cx) {
        if head == GONE {
            self.at = Item::Count;
            return self.filter(Show::Closed, home, cx);
        }
        self.turn(head);
        let folded = self.folded(head);
        self.at = if folded {
            Item::Head(head.into())
        } else {
            // Its name is no place for the highlight any more, so the first session gets it.
            let sections = self.sections(home);
            let group = sections.iter().find(|section| section.head == head);
            let first = group.and_then(|group| group.sessions.first());
            first.map_or(Item::Count, |first| Item::Session(first.id.clone()))
        };
        self.settle(true, home, cx);
    }

    /// Esc takes back one thing at a time: the search, the chapters, and then the filter.
    /// Without any of them, the next part gets it.
    fn back(&mut self, home: &Home, cx: &Cx) -> bool {
        if self.open && self.field.is_empty() {
            self.close(home, cx);
        } else if self.open {
            self.field.take();
            self.typed(home, cx);
        } else if !self.told.is_empty() {
            self.told.clear();
            if let Item::Chapter(id, _) | Item::View(id) = &self.at {
                self.at = Item::Session(id.clone());
            }
            self.settle(true, home, cx);
        } else if self.show != Show::All {
            self.filter(Show::All, home, cx);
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

    /// The other order. In a search nobody would see it change.
    fn reorder(&mut self, home: &Home, cx: &Cx) {
        if !self.searches() {
            self.by_time = !self.by_time;
            self.settle(true, home, cx);
        }
    }

    fn turn(&mut self, head: &str) {
        if !self.turned.remove(head) {
            self.turned.insert(head.into());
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
        if key.code == Code::Tab && key.shift && !key.ctrl && !key.alt {
            self.reorder(home, cx);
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
            (Code::Home, _) if self.open => self.go(0, &items),
            (Code::End, _) if self.open => self.go(usize::MAX, &items),
            (Code::Tab, _) => self.filter(self.next(home), home, cx),
            (Code::Esc, _) => {
                if !self.back(home, cx) {
                    return Did::Pass;
                }
            }
            (Code::Enter, Item::Session(id) | Item::Chapter(id, _)) => return open(home, &id),
            (Code::Enter, Item::View(id)) => return open_view(id),
            (Code::Enter | Code::Right, Item::Head(head)) => self.press_head(&head, home, cx),
            (Code::Enter, Item::Count) if self.show != Show::All => {
                self.filter(Show::All, home, cx);
            }
            (Code::Enter, Item::Count) if !self.open => self.start(home, cx),
            (Code::Right, Item::Session(id)) => {
                if !self.has_chapters(&id, home)
                    && !self.inline(&id, home, cx)
                    && attachment(home, &id).is_none()
                {
                    return Did::And(Then::Say("This session has no chapters so far.".into()));
                }
                self.told.insert(id);
            }
            (Code::Left, Item::Session(id)) if !self.told.contains(&id) => {
                self.fold_around(&id, home, cx);
            }
            (Code::Left, Item::Session(id) | Item::View(id) | Item::Chapter(id, _)) => {
                self.told.remove(&id);
                self.at = Item::Session(id);
                self.settle(true, home, cx);
            }
            (Code::Enter | Code::Left | Code::Right, _) => {}
            _ => return self.write(key, home, cx),
        }
        Did::Done
    }

    /// Folds the group of a session, where the list names the groups.
    fn fold_around(&mut self, id: &str, home: &Home, cx: &Cx) {
        let sections = self.sections(home);
        let named = sections.iter().filter(|section| section.head != OUTSIDE);
        let several = named.count() > 1;
        let around = around(&sections, id);
        if let Some(head) = around.filter(|head| head == OUTSIDE || several && !head.is_empty()) {
            self.press_head(&head, home, cx);
        }
    }

    /// Opens the chapters of a session, or closes them, after a tap. The preview can be about a
    /// session in a folded group.
    fn turn_chapters(&mut self, id: &str, home: &Home) {
        self.at = Item::Session(id.into());
        if self.told.remove(id) {
            return;
        }
        self.told.insert(id.into());
        let around = around(&self.sections(home), id);
        if let Some(head) = around.filter(|head| self.folded(head)) {
            self.turn(&head);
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
    fn head(&self, home: &Home, _cx: &Cx) -> Option<Head> {
        if !self.open && !has_open(home) && home.recently_closed == 0 {
            return None;
        }
        let left = if self.searches() {
            vec![Token::new(Tone::Dim, self.results(home))]
        } else {
            self.counts(home)
        };
        let head = Head::of(Which::Sessions).left(left).right(self.order());
        Some(head.tap("list"))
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
            Item::View(id) => {
                let left = attachment(home, id)
                    .map(|c| whole(Tone::Dim, &c.finding))
                    .into_iter()
                    .collect();
                (left, enter("open view"))
            }
            Item::Chapter(id, number) => {
                let chapters = home.chapters.iter().chain(&self.closed_chapters);
                let mut chapters = chapters.filter(|c| c.session == *id && c.number == *number);
                // A narrow row has only the title.
                let words = chapters.next().map_or("", |c| match &*c.summary {
                    "" => &c.title,
                    summary => summary,
                });
                (
                    vec![whole(Tone::Dim, words)],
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
            ("show", nth) => {
                let all = [Show::All, Show::Working, Show::Done, Show::Closed];
                let show = all
                    .into_iter()
                    .find(|show| (*show as usize).to_string() == nth);
                self.filter(show.unwrap_or_default(), home, cx);
            }
            ("sort", _) => self.reorder(home, cx),
            ("head", head) => self.press_head(head, home, cx),
            ("chapters", id)
                if self.has_chapters(id, home)
                    || self.inline(id, home, cx)
                    || attachment(home, id).is_some() =>
            {
                self.turn_chapters(id, home)
            }
            ("view", id) if attachment(home, id).is_some() => return open_view(id.into()),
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

    fn focus_input(&mut self, _home: &Home, _cx: &Cx) -> bool {
        if !self.open {
            return false;
        }
        self.field.move_to_end();
        true
    }

    /// The highlight goes on from the part above or below. In a wide pane the loop leads it.
    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        if !self.open && !cx.tiles {
            match from {
                From::Tab => self.settle(true, home, cx),
                From::Above => self.go(0, &self.items(home, cx)),
                From::Below => self.go(usize::MAX, &self.items(home, cx)),
            }
            self.follow(home, cx);
        }
    }

    fn open(&self) -> bool {
        self.open
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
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
        json!({ "by_time": self.by_time, "turned": self.turned })
    }

    fn restore(&mut self, saved: Value) {
        self.by_time = saved["by_time"].as_bool().unwrap_or_default();
        self.turned = serde_json::from_value(saved["turned"].clone()).unwrap_or_default();
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
