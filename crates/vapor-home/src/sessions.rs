// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The count of sessions, and the list it opens.
//!
//! The list follows Rex: its groups, its tabs, and its order. [`Sessions::rows`] makes every
//! row. Both drawing and moving use it, so the highlight can't reach a row that isn't shown.
//!
//! In a large pane the sessions stand under the count while the list is closed. See [`short`].
//! In a wide one they stand in columns of their own. See [`wide`].

mod short;
mod wide;

use crate::cursor::{Field, Typed};
use crate::find::{Chapters, Marked};
use crate::tiles::{self, model};
use crate::view::{
    CellWidth, Code, Cx, Did, From, Key, Line, Part, Piece, Stick, Tap, Then, Tiles, Tone, age,
    cut, wrap,
};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use vapor_core::find::{At, CLOSED, Found, How, Query, Text};
use vapor_proto::home::{
    Chapter, Client, Home, HomeReply, HomeRequest, Mission, MissionState, Place, SUMMARY_FUEL,
    Session, SessionState, Summaries,
};

/// The headings of the sessions that aren't in Rex. They start folded.
const OUTSIDE: &str = "outside";
const GONE: &str = "closed";
/// With less room than this, the model leaves its place to the title.
const WIDE: u16 = 64;
/// The offer to write chapter summaries.
const OFF: &str = "Chapter summaries are off, so a search finds only titles.";
const YES: &str = " Turn on ";

/// Something that can have the highlight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Item {
    /// The count, while the list is closed.
    #[default]
    Count,
    Head(String),
    Session(String),
    /// A chapter of a session, by its number.
    Chapter(String, u32),
    /// The offer to write chapter summaries.
    Offer,
}

/// The sessions that the list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    Working,
    Done,
    Closed,
    /// Those that run in another terminal. Tab doesn't lead here.
    Outside,
}

/// A row, and the item whose first row it is.
type Row = (Option<Item>, Line);

/// The sessions under one heading. A list without groups has one without a heading.
struct Section<'a> {
    head: String,
    name: &'a str,
    sessions: Vec<&'a Session>,
}

/// What every row of one frame needs.
struct Draw<'a> {
    home: &'a Home,
    cx: &'a Cx,
    chapters: Chapters<'a>,
    /// How wide the column with the names of the groups is.
    names: usize,
    /// Rows for each session. Without a number, one takes two only while it says something.
    each: Option<usize>,
}

#[derive(Debug, Default)]
pub struct Sessions {
    /// The list is there, or in a wide pane the search.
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
    /// Someone turned to the offer of summaries under a search, so it says what a yes means.
    reads: bool,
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

/// How many are working, and how many are done.
fn tally<'a>(sessions: impl Iterator<Item = &'a Session>) -> (usize, usize) {
    let (mut working, mut done) = (0, 0);
    for session in sessions {
        if session.state.counts_as_working() {
            working += 1;
        } else {
            done += 1;
        }
    }
    (working, done)
}

/// `9 working / 3 done`, with only the kinds that there are.
fn count((working, done): (usize, usize)) -> String {
    match (working, done) {
        (0, done) => format!("{done} done"),
        (working, 0) => format!("{working} working"),
        (working, done) => format!("{working} working / {done} done"),
    }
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

/// The count of the open sessions, or nothing without any. It names those outside Rex only
/// when there are no others.
fn count_open(home: &Home) -> Option<String> {
    let outside = home.sessions.iter();
    let outside = outside.filter(|s| own(home, s) && s.place == Place::Elsewhere);
    let outside = outside.count();
    match (tally(open_in_rex(home)), outside) {
        ((0, 0), 0) => None,
        ((0, 0), outside) => Some(format!("{outside} outside Rex")),
        (counts, _) => Some(count(counts)),
    }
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

fn pad(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(text.width())))
}

/// Opens the pane of a session, and brings a closed one back.
fn open(home: &Home, id: &str) -> Did {
    match home.session(id) {
        Some(session) if session.place == Place::Elsewhere => Did::And(Then::Say(format!(
            "This session runs outside Rex, in {}.",
            session.folder
        ))),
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
        let at_first = [OUTSIDE, GONE].contains(&head);
        self.can_fold() && at_first != self.turned.contains(head)
    }

    fn shows(&self, session: &Session) -> bool {
        let fits = match self.show {
            Show::All => true,
            Show::Working => session.state.counts_as_working(),
            Show::Done => session.state == SessionState::Done,
            Show::Closed => session.state == SessionState::Closed,
            Show::Outside => session.place == Place::Elsewhere,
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
                Place::Nowhere => closed.push(session),
            }
        }
        if self.by_time {
            self.sort(&mut inside);
        } else {
            inside.sort_by_key(|&session| place(home, session));
        }
        let mut sections: Vec<Section> = Vec::new();
        for session in inside {
            let (head, name) = if self.by_time {
                (String::new(), "")
            } else {
                (format!("in {}", group(session)), group_name(home, session))
            };
            match sections.iter_mut().find(|section| section.head == head) {
                Some(section) => section.sessions.push(session),
                None => sections.push(Section {
                    head,
                    name,
                    sessions: vec![session],
                }),
            }
        }
        // The count above them says it already.
        let head = |show, head| if self.show == show { "" } else { head };
        let (far, gone) = (head(Show::Outside, OUTSIDE), head(Show::Closed, GONE));
        for (head, name, mut sessions) in [(far, "Outside Rex", outside), (gone, "Closed", closed)]
        {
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

    /// The offer to write summaries stays until the person answers it. After a no, it is back
    /// where summaries would have helped: under a search that found nothing.
    fn offers(&self, home: &Home) -> bool {
        let mut logins = home.usage.logins.iter();
        match home.summaries {
            Summaries::On => false,
            Summaries::Off if !logins.any(|login| login.client == Client::Claude) => false,
            _ if self.searches() => self.found.is_empty() && self.answered(),
            summaries => self.can_fold() && summaries == Summaries::NotAsked,
        }
    }

    /// Whether the offer says what a yes means once it has the highlight. Under a search that
    /// found nothing, the highlight comes there by itself, so there it waits for a first yes.
    fn explains(&self) -> bool {
        self.reads || !self.searches()
    }
}

// ---- The rows ----

impl Sessions {
    fn rows(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        let mut rows = if self.open {
            self.list(home, cx)
        } else {
            self.short(home, cx)
        };
        let mut items = rows.iter().filter_map(|(item, _)| item.as_ref());
        // A pane that has just become smaller may not show the session with the highlight.
        let shown = items.any(|item| *item == self.at);
        let at = if shown { &self.at } else { &Item::Count };
        for (item, line) in &mut rows {
            if let Some(item) = item {
                line.marked = cx.focused && item == at;
            }
        }
        rows
    }

    fn draw<'a>(
        &'a self,
        sections: &[Section],
        each: Option<usize>,
        home: &'a Home,
        cx: &'a Cx,
    ) -> Draw<'a> {
        let sessions = sections.iter().flat_map(|section| &section.sessions);
        let names = sessions.filter_map(|session| self.whereabouts(home, session));
        Draw {
            home,
            cx,
            // Only the list looks into them, and there may be thousands.
            chapters: if self.open {
                self.chapters(home)
            } else {
                Chapters::default()
            },
            names: names.map(|name| name.width()).max().unwrap_or_default(),
            each,
        }
    }

    /// Where a session is, when no heading above it says so.
    fn whereabouts(&self, home: &Home, session: &Session) -> Option<String> {
        match session.place {
            Place::Rex { .. } if self.by_time || self.searches() => {
                Some(cut(group_name(home, session), 12))
            }
            Place::Elsewhere if self.searches() => Some("Outside Rex".into()),
            _ => None,
        }
    }

    fn list(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        #[cfg(test)]
        tests::LISTS.with(|lists| lists.update(|n| n + 1));
        let sections = self.sections(home);
        let draw = self.draw(&sections, None, home, cx);
        let mut rows = self.header(home, cx);
        let mut after_folded = false;
        for section in &sections {
            // Folded headings stand together.
            if !after_folded {
                rows.push((None, Line::blank()));
            }
            if !section.head.is_empty() {
                rows.push(self.heading(section, cx));
            }
            after_folded = self.folded(&section.head);
            if after_folded {
                continue;
            }
            let tabs: Vec<_> = section.sessions.iter().map(|s| self.tab(s)).collect();
            let joins = |a: usize, b: usize| {
                let tab = |i: usize| tabs.get(i).copied().flatten();
                tab(a).is_some() && tab(a) == tab(b)
            };
            for (i, session) in section.sessions.iter().enumerate() {
                let edges = (joins(i.wrapping_sub(1), i), joins(i, i + 1));
                self.session(&draw, session, edges, &mut rows);
            }
        }
        if self.offers(home) {
            self.offer(home, cx, &mut rows);
        }
        rows
    }

    /// The tab that a bracket shows. Only Rex's own order keeps the sessions of a tab together.
    fn tab<'a>(&self, session: &'a Session) -> Option<&'a str> {
        match &session.place {
            Place::Rex { tab, .. } if !self.by_time && !self.searches() => Some(tab),
            _ => None,
        }
    }

    /// The count and the search, which stay while the rest scrolls.
    fn header(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        let count = self.headline(home);
        let right = self.order(count.width(), cx);
        let count = Line::new("count", vec![Piece::tap(Tone::Text, count, "show")]).right(right);
        let hint = if home.chapters.is_empty() && self.closed_chapters.is_empty() {
            "Find in titles"
        } else {
            "Find in titles and chapters"
        };
        let field = self.field.lines("find", hint, &Cx { rows: 1, ..*cx });
        let stick = Stick::Top;
        let rows = std::iter::once(count).chain(field);
        rows.map(|line| (None, Line { stick, ..line })).collect()
    }

    /// What stands at the right of a count with this many cells, as far as there is room: the
    /// search while it is closed, and the order. A search has an order of its own.
    fn order(&self, count: usize, cx: &Cx) -> Vec<Piece> {
        let words = match (self.searches(), self.by_time) {
            (true, _) => return Vec::new(),
            (false, true) => ["Last updated", "Updated"],
            (false, false) => ["Rex order", "Rex"],
        };
        let mut right = Vec::new();
        if !self.open {
            right.push(Piece::tap(Tone::Dim, "Find", "find"));
            right.push(Piece::new(Tone::Dim, "   "));
        }
        let used: usize = right.iter().map(Piece::width).sum();
        let room = usize::from(cx.width).saturating_sub(count + 2 + used);
        let Some(order) = words.into_iter().find(|words| words.width() <= room) else {
            return Vec::new();
        };
        right.push(Piece::tap(Tone::Dim, order, "sort"));
        right
    }

    /// The count of what is shown, such as `9 working / 3 done`, or `2 open / 1 closed` in a
    /// search.
    fn headline(&self, home: &Home) -> String {
        let shown = self.all(home).filter(|session| self.shows(session));
        let (closed, open): (Vec<_>, Vec<_>) =
            shown.partition(|session| session.state == SessionState::Closed);
        let (closed, open) = (closed.len(), open.len());
        if self.searches() && self.found.is_empty() && self.answered() {
            return "Nothing found".into();
        }
        // The daemon sends no more than this, so there may be others.
        let full = closed >= CLOSED;
        let more = if full { "+" } else { "" };
        let (working, done) = tally(open_in_rex(home));
        match (self.show, self.searches()) {
            (Show::Closed, true) if full => format!("Best {closed} closed"),
            (Show::Closed, false) if full => format!("Last {closed} closed"),
            (Show::Closed, _) => format!("{closed} closed"),
            (Show::Outside, _) => format!("{open} outside Rex"),
            (Show::Working, true) => format!("{open} working"),
            (Show::Done, true) => format!("{open} done"),
            (Show::All, true) if closed == 0 => format!("{open} open"),
            (Show::All, true) if open == 0 => format!("{closed}{more} closed"),
            (Show::All, true) => format!("{open} open / {closed}{more} closed"),
            (Show::Working, false) => format!("{working} working"),
            (Show::Done, false) => format!("{done} done"),
            (Show::All, false) => count_open(home).unwrap_or_else(|| "No open sessions".into()),
        }
    }

    fn heading(&self, section: &Section, cx: &Cx) -> Row {
        let key = format!("head {}", section.head);
        let mut line = Line::new(&*key, vec![Piece::new(Tone::Text, section.name)]);
        let (working, done) = tally(section.sessions.iter().copied());
        let count = match &*section.head {
            // Only the newest ones are here, so nobody knows how many there are.
            GONE if done >= CLOSED => String::new(),
            OUTSIDE | GONE => (working + done).to_string(),
            _ if cx.narrow() => format!("{working} / {done}"),
            _ => count((working, done)),
        };
        line.right = vec![Piece::new(Tone::Dim, count)];
        line.stick = Stick::Heading;
        line.tap = self.can_fold().then_some(Tap(key));
        let item = line.tap.as_ref().map(|_| Item::Head(section.head.clone()));
        (item, line)
    }

    /// A session takes one row or two. With its chapters open, they take the second one's place.
    fn session(&self, draw: &Draw, session: &Session, edges: (bool, bool), rows: &mut Vec<Row>) {
        let id = &*session.id;
        let tap = Some(Tap(format!("open {id}")));
        let right = self.right(draw, session);
        let mut under = match draw.each {
            Some(1) => Vec::new(),
            _ => self.under(draw, session),
        };
        let mut title = vec![Piece::session(session), Piece::new(Tone::Text, " ")];
        if draw.each == Some(2) && under.is_empty() {
            // As in a tile, a long title goes on where nothing else stands.
            let used = right.iter().map(Piece::width).sum::<usize>() + 4;
            let room = usize::from(draw.cx.width).saturating_sub(used).max(8);
            let rows = tiles::start(&session.title, room, 2).into_iter();
            let mut rows = rows.map(|row| Piece::new(Tone::Title, row));
            title.extend(rows.next());
            under.extend(rows);
        } else {
            title.extend(
                self.searched(Marked::default(), session, &session.title, Text::Title)
                    .pieces(Tone::Title, usize::MAX),
            );
        }
        let mut line = Line::new(id, title).right(right);
        line.tap = tap.clone();
        line.edge = match edges {
            (false, false) => None,
            (false, true) => Some('╭'),
            (true, true) => Some('│'),
            (true, false) => Some('╰'),
        };
        rows.push((Some(Item::Session(id.into())), line));
        let edge = edges.1.then_some('│');
        if draw.each.is_none()
            && let Some(words) = tiles::launch_line(session, draw.home)
        {
            let mut line = Line::new(
                id,
                vec![Piece::new(
                    Tone::Dim,
                    cut(&words, usize::from(draw.cx.width).saturating_sub(2)),
                )],
            );
            (line.indent, line.tap, line.edge) = (2, tap.clone(), edge);
            rows.push((None, line));
        }
        if self.told.contains(id) && !draw.chapters.get(id).is_empty() {
            self.chapter_rows(draw, session, edge, rows);
            return;
        }
        if draw.each == Some(2) || !under.is_empty() {
            let mut line = Line::new(id, under);
            (line.indent, line.tap, line.edge) = (2, tap, edge);
            rows.push((None, line));
        }
    }

    /// Adds a text of a session to a line, with the letters that the search found.
    fn searched(&self, line: Marked, session: &Session, text: &str, kind: Text) -> Marked {
        let found = self.found.get(&session.id);
        let how = found.map_or(How::Start, |found| found.how);
        line.searched(text, kind, &self.query, how)
    }

    fn right(&self, draw: &Draw, session: &Session) -> Vec<Piece> {
        let cx = draw.cx;
        if session.state == SessionState::Closed {
            let time = tiles::time(session.updated, cx.now, cx.utc_offset);
            let closed = if cx.narrow() { "" } else { "closed " };
            return vec![Piece::new(Tone::Dim, format!("{closed}{time}"))];
        }
        let mut right = Vec::new();
        let mut say = |text: String| right.push(Piece::new(Tone::Dim, text));
        let name = self.whereabouts(draw.home, session);
        if let Some(name) = name.filter(|_| !cx.narrow()) {
            say(pad(&name, draw.names + 3));
        }
        if cx.width >= WIDE {
            say(pad(&model(session), 16));
        }
        say(format!("{:>4}", age(cx.now, session.updated)));
        right
    }

    /// The second row of a session: the line that the search found, or what it does.
    fn under(&self, draw: &Draw, session: &Session) -> Vec<Piece> {
        let line = self.match_in(draw.chapters.get(&session.id), session);
        let line = line.unwrap_or_else(|| Marked::default().plain(&self.doing(draw, session)));
        line.pieces(Tone::Dim, usize::from(draw.cx.width).saturating_sub(2))
    }

    /// The line that the search found, unless that is the title.
    fn match_in(&self, chapters: &[&Chapter], session: &Session) -> Option<Marked> {
        let line = Marked::default();
        match self.found.get(&session.id)?.at {
            At::Chapter(n) => {
                let (chapter, of) = (chapters.get(n)?, chapters[0].number);
                let mut line = line.plain(&format!("Chapter {} of {of}", chapter.number));
                if !chapter.title.is_empty() {
                    line = line.plain(", ");
                    line = self.searched(line, session, &chapter.title, Text::Title);
                }
                let line = line.plain(". ");
                Some(self.searched(line, session, &chapter.summary, Text::Summary))
            }
            At::Summary => Some(self.searched(line, session, &session.summary, Text::Summary)),
            At::Title => None,
        }
    }

    /// What a session does. In the list, one that is done says so only while it has the
    /// highlight.
    fn doing(&self, draw: &Draw, session: &Session) -> String {
        let here = matches!(&self.at, Item::Session(id) if *id == session.id);
        let says = draw.each.is_some() || here && draw.cx.focused;
        match session.state {
            SessionState::Done | SessionState::Closed if !says => String::new(),
            _ => tiles::doing(session, draw.home, draw.cx),
        }
    }

    /// The chapters, the current one first. Without room beside them, each summary stands
    /// under its title.
    fn chapter_rows(
        &self,
        draw: &Draw,
        session: &Session,
        edge: Option<char>,
        rows: &mut Vec<Row>,
    ) {
        let chapters = draw.chapters.get(&session.id);
        let last = chapters.iter().map(|chapter| chapter.number).max();
        let digits = last.unwrap_or_default().to_string().len();
        let room = usize::from(draw.cx.width).saturating_sub(2 + digits + 2);
        let titles = chapters.iter().map(|chapter| chapter.title.width());
        let column = if draw.cx.width < WIDE {
            0
        } else {
            titles.max().unwrap_or_default().min(room / 2) + 3
        };
        let find = |text: &str, kind, tone| {
            self.searched(Marked::default(), session, text, kind)
                .pieces(tone, usize::MAX)
        };
        for chapter in chapters {
            let id = format!("{}/{}", session.id, chapter.number);
            let new = |indent: usize, left| Line {
                indent: u16::try_from(indent).unwrap_or(u16::MAX),
                edge,
                tap: Some(Tap(format!("open {}", session.id))),
                ..Line::new(&*id, left)
            };
            let number = format!("{:>digits$}  ", chapter.number);
            let mut head = vec![Piece::new(Tone::Dim, number)];
            let summary = wrap(&chapter.summary, room - column, 0).into_iter();
            let mut summary = summary.filter(|text| !text.is_empty());
            if column == 0 {
                head.extend(find(&chapter.title, Text::Title, Tone::Text));
            } else {
                let title = cut(&chapter.title, column - 3);
                let gap = " ".repeat(column - title.width());
                head.extend(find(&title, Text::Title, Tone::Text));
                head.push(Piece::new(Tone::Text, gap));
                let first = summary.next().unwrap_or_default();
                head.extend(find(&first, Text::Summary, Tone::Dim));
            }
            let item = Item::Chapter(session.id.clone(), chapter.number);
            rows.push((Some(item), new(2, head)));
            let indent = 2 + digits + 2 + column;
            rows.extend(summary.map(|text| {
                let text = find(&text, Text::Summary, Tone::Dim);
                (None, new(indent, text))
            }));
        }
    }

    /// The offer to write summaries. It says what a yes means before anyone can say yes.
    fn offer(&self, home: &Home, cx: &Cx, rows: &mut Vec<Row>) {
        let width = usize::from(cx.width);
        let line = |piece| Line {
            tap: Some(Tap("offer".into())),
            ..Line::new("offer", vec![piece])
        };
        let say = |text| line(Piece::new(Tone::Dim, text));
        let off = wrap(OFF, width.saturating_sub(YES.len()), 0);
        let mut lines: Vec<_> = off.into_iter().map(say).collect();
        if self.at == Item::Offer && self.explains() {
            lines.extend(wrap(&means(home), width, 0).into_iter().map(|text| Line {
                asks: true,
                ..say(text)
            }));
            lines.push(line(Piece::new(Tone::On, YES)));
        } else {
            lines[0].right = vec![Piece::new(Tone::Text, YES.trim())];
        }
        rows.push((None, Line::blank()));
        let first = rows.len();
        rows.extend(lines.into_iter().map(|line| (None, line)));
        rows[first].0 = Some(Item::Offer);
    }
}

/// What a yes to summaries means.
fn means(home: &Home) -> String {
    let logins = home.usage.logins.iter();
    let logins = match logins.filter(|l| l.client == Client::Claude).count() {
        0 | 1 => "your Claude login pays",
        _ => "your Claude logins pay",
    };
    format!(
        "Vapor can write them for new sessions. It sends text from the sessions of every client to \
         Claude, and {logins}: at most {SUMMARY_FUEL} cents a day at API prices."
    )
}

// ---- What the person does ----

impl Sessions {
    fn items(&self, home: &Home, cx: &Cx) -> Vec<Item> {
        let rows = self.rows(home, cx).into_iter();
        rows.filter_map(|(item, _)| item).collect()
    }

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

    /// Whether there is a tile for what has the highlight.
    fn stands(&self, home: &Home) -> bool {
        let sections = self.sections(home);
        let mut sessions = sections.iter().flat_map(|section| &section.sessions);
        match &self.at {
            Item::Count => true,
            Item::Head(head) => sections.iter().any(|section| section.head == *head),
            Item::Session(id) | Item::Chapter(id, _) => sessions.any(|session| session.id == *id),
            Item::Offer => self.offers(home),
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
        self.reads = false;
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

    /// Opens the list, or the search in a wide pane.
    fn start(&mut self, home: &Home, cx: &Cx) {
        if home.recently_closed > 0 && !has_open(home) {
            self.show = Show::Closed;
        }
        self.open = true;
        self.field = Field::one_line();
        self.settle(true, home, cx);
    }

    fn close(&mut self, cx: &Cx) {
        (self.open, self.reads) = (false, false);
        self.show = Show::All;
        self.told.clear();
        self.field.take();
        (self.query, self.found) = Default::default();
        if !cx.tiles {
            (self.at, self.index) = (Item::Count, 0);
        }
    }

    /// The next filter that shows something.
    fn next(&self, home: &Home) -> Show {
        let (working, done) = tally(open_in_rex(home));
        let closed = self.all(home).any(|s| s.state == SessionState::Closed);
        let shows = [
            (Show::Working, working > 0),
            (Show::Done, done > 0),
            (Show::Closed, closed),
        ];
        let mut rest = shows.into_iter().skip(self.show as usize);
        let next = rest.find(|(_, any)| *any);
        next.map_or(Show::All, |(show, _)| show)
    }

    /// Shows only some of the sessions. Esc ends that together with the search.
    fn filter(&mut self, show: Show, home: &Home, cx: &Cx) {
        if !self.open {
            self.start(home, cx);
        }
        self.show = show;
        self.settle(true, home, cx);
    }

    /// Shows a group that stands behind its name.
    fn only(&mut self, head: &str, home: &Home, cx: &Cx) {
        let show = if head == GONE {
            Show::Closed
        } else {
            Show::Outside
        };
        self.filter(show, home, cx);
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

    /// A yes to the offer. The first one may only show what it means.
    fn accept(&mut self) -> Did {
        let explained = self.explains();
        self.reads = true;
        if explained { turn_on() } else { Did::Done }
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
        if key.code == Code::Char('f') && key.ctrl && !key.alt {
            if !self.open {
                self.start(home, cx);
            }
            return Did::Done;
        }
        if !self.open {
            return self.press_short(key, home, cx);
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
        match items.iter().position(|item| *item == self.at) {
            Some(here) => self.index = here,
            None => self.at = Item::Count,
        }
        // Most sessions take two rows.
        let page = usize::from(cx.rows / 2).max(1);
        match (key.code, self.at.clone()) {
            (Code::Up, _) if self.index == 0 => return Did::Pass,
            (Code::Down, _) if self.index + 1 >= items.len() => return Did::Pass,
            (Code::Up, _) => self.go(self.index - 1, &items),
            (Code::Down, _) => self.go(self.index + 1, &items),
            (Code::PageUp, _) => self.go(self.index.saturating_sub(page), &items),
            (Code::PageDown, _) => self.go(self.index + page, &items),
            (Code::Home, _) => self.go(0, &items),
            (Code::End, _) => self.go(usize::MAX, &items),
            (Code::Tab, _) => self.filter(self.next(home), home, cx),
            (Code::Esc, _) if self.field.is_empty() => self.close(cx),
            (Code::Esc, _) => {
                self.field.take();
                self.typed(home, cx);
            }
            (Code::Enter, Item::Session(id) | Item::Chapter(id, _)) => return open(home, &id),
            (Code::Enter, Item::Head(head)) => self.turn(&head),
            (Code::Enter, Item::Offer) => return self.accept(),
            (Code::Right, Item::Head(head)) if self.folded(&head) => self.turn(&head),
            (Code::Left, Item::Head(head)) if !self.folded(&head) => self.turn(&head),
            (Code::Right, Item::Session(id)) => {
                if self.chapters(home).get(&id).is_empty() {
                    return Did::And(Then::Say("This session has no chapters so far.".into()));
                }
                self.told.insert(id);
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

    /// Gives a key to the search field.
    fn write(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        match self.field.key(key, cx) {
            Typed::Pass => return Did::Pass,
            Typed::Moved => {}
            Typed::Changed => self.typed(home, cx),
        }
        Did::Done
    }
}

fn turn_on() -> Did {
    Did::And(Then::Ask(HomeRequest::Summaries { on: true }))
}

impl Part for Sessions {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut rows = self.rows(home, cx);
        if !self.open {
            rows = self.page(rows, cx);
        }
        rows.into_iter().map(|(_, line)| line).collect()
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let did = self.press(key, home, cx);
        self.note_open(&did);
        did
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        self.tap_at(tap, 0, home, cx)
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        let was = self.at.clone();
        let mut did = Did::Done;
        match tap.0.split_once(' ').unwrap_or((&tap.0, "")) {
            ("list" | "find", _) => self.start(home, cx),
            ("show", _) => self.filter(self.next(home), home, cx),
            ("sort", _) => self.reorder(home, cx),
            ("head", head) if cx.tiles || !self.open => self.only(head, home, cx),
            ("head", head) => {
                self.at = Item::Head(head.into());
                self.turn(head);
            }
            ("open", id) => {
                self.at = Item::Session(id.into());
                did = open(home, id);
            }
            // The first tap shows what a yes means, and the second one says yes.
            ("offer", _) if was == Item::Offer && !cx.tiles => did = self.accept(),
            ("offer", _) => (self.at, self.reads) = (Item::Offer, true),
            ("yes", _) => did = turn_on(),
            _ => {
                self.field.tap(tap, cell, cx);
            }
        }
        self.settle(true, home, cx);
        self.note_open(&did);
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

    /// The highlight goes on from the part above or below. In a wide pane the loop leads it.
    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        if !self.open && !cx.tiles {
            let to = if from == From::Above { 0 } else { usize::MAX };
            self.go(to, &self.items(home, cx));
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
            self.close(cx);
        }
        if std::mem::take(&mut self.unanswered) {
            self.asked = None;
        }
        if self.open {
            self.look(home);
        }
        if self.open || cx.tiles || cx.room.is_some() {
            self.settle(false, home, cx);
        }
    }

    /// The closed sessions that fit the search, once for the same words, and again when others
    /// could fit.
    fn wants(&mut self, home: &Home, cx: &Cx) -> Option<HomeRequest> {
        let words = self.field.text().trim().to_owned();
        let ask = Some((home.closed, words.clone()));
        let shows = self.open || (cx.tiles || cx.room.is_some()) && has_open(home);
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

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        self.more(key, home, cx)
    }

    fn looks_at(&self, key: &str, home: &Home) -> Vec<String> {
        let session = self.session_of(key, home);
        session.map(|s| s.id.clone()).into_iter().collect()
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
