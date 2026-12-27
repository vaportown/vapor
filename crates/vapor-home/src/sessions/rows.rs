// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The rows of the list. [`Sessions::rows`] makes every one of them, for drawing and for moving,
//! so the highlight can't reach a row that isn't shown.
//!
//! The list has the rows that the other parts leave free, and the whole pane while its search is
//! open. The titles come first. With more room there are the names of the groups, and then what
//! goes on in each session, from the first one down. With less room some titles are out of view
//! until the highlight comes to them. Live updates leave these rows in place.

use super::{GONE, Item, NONE, OUTSIDE, Row, Section, Sessions, Show};
use crate::find::{Chapters, Marked};
use crate::fit::{self, Token};
use crate::view::{CellWidth, Cx, Line, Piece, Stick, Tap, Tone, cut, wrap};
use crate::{doing, tiles};
use std::collections::{HashMap, HashSet};
use vapor_core::find::{At, How, Text};
use vapor_core::usage_outlook::short;
use vapor_proto::home::{Chapter, Home, Live, Place, Session, SessionState, TurnEnd};

/// With less room than this, the summary of a chapter stands under its title.
const WIDE: u16 = 64;

/// What there is besides the titles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Extras {
    /// The names of the groups.
    names: bool,
    /// The rows after the last group, which lead to other sessions.
    rest: bool,
    /// The sessions from the first one on that have a second row.
    second: usize,
}

/// From this width on, a row has room for the model with its level beside a title of 35 cells.
const ROOMY: u16 = 63;

/// The one place that decides how much of the list a number of free rows shows. The names of
/// the groups come before the second rows, or after this many of them.
const fn extras(room: usize, titles: usize, rest: usize, names: usize, after: usize) -> Extras {
    let names = if titles + rest + names + after <= room {
        names
    } else {
        0
    };
    let rest = if titles + rest <= room { rest } else { 0 };
    Extras {
        names: names > 0,
        rest: rest > 0,
        second: room.saturating_sub(titles + rest + names),
    }
}

/// Moving the highlight needs only the stops. Scrolling needs their
/// vertical positions, and drawing also needs the words.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Stops,
    Positions,
    Paint,
}

/// What every row of one frame needs.
struct Draw<'a> {
    home: &'a Home,
    cx: &'a Cx,
    chapters: Chapters<'a>,
    /// Expanded live text has to take the same space during navigation and painting.
    inline: HashMap<&'a str, Vec<Line>>,
    /// What goes on in each session. [`Home::live`] looks through all of them each time.
    live: HashMap<&'a str, &'a [Live]>,
    layout: Layout,
    /// Groups already labeled with their project's badge.
    projects: HashSet<&'a str>,
}

impl Sessions {
    /// Every row that the highlight can reach, and those between them.
    pub(super) fn rows(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        #[cfg(test)]
        super::tests::LISTS.with(|lists| lists.update(|n| n + 1));
        self.mark(self.list(home, cx, Layout::Paint), cx)
    }

    /// The same rows without the words of the sessions. Nobody reads those while the highlight
    /// moves, and among hundreds of sessions they take most of the time.
    pub(super) fn places(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        self.mark(self.list(home, cx, Layout::Positions), cx)
    }

    pub(super) fn items(&self, home: &Home, cx: &Cx) -> Vec<Item> {
        self.list(home, cx, Layout::Stops)
            .into_iter()
            .filter_map(|(item, _)| item)
            .collect()
    }

    fn mark(&self, mut rows: Vec<Row>, cx: &Cx) -> Vec<Row> {
        let mut items = rows.iter().filter_map(|(item, _)| item.as_ref());
        // The session with the highlight may have gone a moment ago.
        let first = items.clone().next().cloned();
        let shown = items.any(|item| *item == self.at);
        let at = if shown {
            Some(&self.at)
        } else {
            first.as_ref()
        };
        for (item, line) in &mut rows {
            line.marked = cx.focused && item.is_some() && item.as_ref() == at;
        }
        rows
    }

    fn list(&self, home: &Home, cx: &Cx, layout: Layout) -> Vec<Row> {
        let sections = self.sections(home);
        // Rows that lead to the sessions outside Rex and to the closed ones. They stand at the
        // end, and no search or filter needs them.
        let (rest, groups): (Vec<_>, Vec<_>) = sections
            .into_iter()
            .partition(|section| section.head == OUTSIDE);
        let closed = self.can_fold() && home.recently_closed > 0;
        // The name of one group alone can be missing, and then nothing would say that it is
        // folded.
        let several = groups.len() > 1;
        let folded = |section: &Section| several && self.folded(&section.head);
        let named = groups.iter().any(|group| !group.head.is_empty())
            && (several
                || groups[0]
                    .sessions
                    .first()
                    .is_some_and(|s| label(home, s).is_some()));
        let shown = groups.iter().filter(|group| !folded(group));
        let shown: Vec<_> = shown.flat_map(|group| &group.sessions).copied().collect();

        // Nobody looks into the chapters of sessions that don't show them, and there may be
        // thousands.
        let chapters = if self.open || !self.told.is_empty() {
            self.chapters(home)
        } else {
            Chapters::default()
        };
        let mut inline = HashMap::new();
        let room = usize::from(cx.room.unwrap_or(cx.rows));
        for id in &self.told {
            if !self.inline(id, home, cx) {
                continue;
            }
            let Some(session) = home.session(id) else {
                continue;
            };
            let width = usize::from(cx.width.saturating_sub(2));
            let recent = tiles::past(session, home.recent(id));
            // Leave the title and overflow marker. With chapters, keep the
            // first chapter reachable even between two overflow markers.
            let reserve = if chapters.get(id).is_empty() && super::attachment(home, id).is_none() {
                2
            } else {
                4
            };
            let lines =
                tiles::activity::inline(session, recent, width, room.saturating_sub(reserve));
            inline.insert(id.as_str(), lines);
        }
        let live = home.live.iter().filter(|_| layout == Layout::Paint);
        let mut draw = Draw {
            projects: HashSet::new(),
            home,
            cx,
            chapters,
            inline,
            live: live.map(|now| (&*now.id, &*now.live)).collect(),
            layout,
        };
        let told: usize = shown.iter().map(|s| self.told_rows(&draw, s)).sum();
        let names = if named { groups.len() } else { 0 };
        let hidden = groups.iter().filter(|group| folded(group)).count();
        // Those that somebody unfolded, or that a filter shows, count like any others.
        let (shut, wide): (Vec<_>, Vec<_>) =
            rest.iter().partition(|section| self.folded(&section.head));
        let wide: usize = wide.iter().map(|section| 1 + section.sessions.len()).sum();
        let after = shut.len() + usize::from(closed);
        let extras = if self.open {
            extras(usize::MAX, 0, after, names, 0)
        } else {
            let room = usize::from(cx.room.unwrap_or_default());
            let titles = shown.len() + hidden + told + wide;
            if room == 0 {
                return Vec::new();
            }
            // The name of one group alone says less than what goes on in its sessions.
            let first = if several {
                0
            } else {
                let second = shown.iter().filter(|s| self.told_rows(&draw, s) == 0);
                second.count()
            };
            extras(room, titles, after, names - hidden.min(names), first)
        };

        let mut rows = if self.open {
            self.field_rows(home, cx)
        } else {
            Vec::new()
        };
        rows.reserve(2 * shown.len());
        if extras.names && layout != Layout::Stops {
            draw.projects = groups
                .iter()
                .filter(|g| project_tone(g, self, home).is_some())
                .map(|g| super::group(g.sessions[0]))
                .collect();
        }
        // A verified handoff has no question card in the queue. Give it
        // the first free detail row before wrapping or showing summaries.
        let waiting = |s: &Session| {
            s.state == SessionState::Done
                && s.turn_end == Some(TurnEnd::Input)
                && self.told_rows(&draw, s) == 0
        };
        let count = shown
            .iter()
            .filter(|s| waiting(s))
            .count()
            .min(extras.second);
        let mut handoffs = 0..count;
        let mut spare = extras.second - count;
        let mut titles = self.titles(&draw, &shown, &mut spare).into_iter();
        let mut second = 0..spare;
        for group in &groups {
            let folded = folded(group);
            if named && (extras.names || folded) {
                rows.push(self.name(group, several, cx, home));
            }
            for session in group.sessions.iter().filter(|_| !folded) {
                let line = titles.next().unwrap_or_default();
                let second = self.told_rows(&draw, session) > 0
                    || (waiting(session) && handoffs.next().is_some())
                    || second.next().is_some();
                self.session(&draw, session, line, second, &mut rows);
            }
        }
        for section in &rest {
            let folded = self.folded(&section.head);
            if !folded || extras.rest {
                rows.push(self.name(section, true, cx, home));
            }
            if !folded {
                let mut spare = if self.open { usize::MAX } else { 0 };
                let mut titles = self
                    .titles(&draw, &section.sessions, &mut spare)
                    .into_iter();
                for session in &section.sessions {
                    let line = titles.next().unwrap_or_default();
                    self.session(&draw, session, line, self.open, &mut rows);
                }
            }
        }
        if closed && extras.rest {
            rows.push(gone(home));
        }
        rows.extend(self.none(home).map(|line| (Some(Item::Count), line)));
        rows
    }

    /// What stands there while the filter shows nothing. Enter and a tap take the filter away.
    pub(super) fn none(&self, home: &Home) -> Option<Line> {
        if self.can_fold() || self.searches() || self.all(home).any(|session| self.shows(session)) {
            return None;
        }
        let words = match self.show {
            Show::Working => "No session is working.",
            Show::Done => "No session is done.",
            _ if self.closed_for.is_none() => "Reading the closed sessions",
            _ => "No closed sessions.",
        };
        Some(Line {
            tap: Some(Tap(format!("show {}", Show::All as usize))),
            ..Line::new(NONE, vec![Piece::new(Tone::Dim, words)])
        })
    }

    /// The search, which stays while the rest scrolls.
    pub(super) fn field_rows(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        let hint = if home.chapters.is_empty() && self.closed_chapters.is_empty() {
            "Find in titles"
        } else {
            "Find in titles and chapters"
        };
        let field = self.field.lines("find", hint, &Cx { rows: 1, ..*cx });
        let stick = Stick::Top;
        let rows = field.into_iter();
        rows.map(|line| (None, Line { stick, ..line })).collect()
    }

    /// The name of a group, as Rex has it. The highlight stops there only while the group is
    /// folded, because it has nothing else to stop at then.
    fn name(&self, section: &Section, folds: bool, cx: &Cx, home: &Home) -> Row {
        let folds = folds && self.can_fold();
        let folded = folds && self.folded(&section.head);
        let count = section.sessions.len();
        let word = if count == 1 { "session" } else { "sessions" };
        let right = if folded {
            format!("{count} {word} folded")
        } else {
            format!("{count} {word}")
        };
        let name = Token::title(
            project_tone(section, self, home).unwrap_or(Tone::Dim),
            section.name,
            8,
        );
        let right = Token::new(Tone::Dim, right).or(1, count.to_string());
        let key = format!("head {}", section.head);
        let line = Line {
            tap: folds.then(|| Tap(key.clone())),
            key,
            stick: if self.open { Stick::Heading } else { Stick::No },
            ..fit::line(vec![name], vec![right], cx.width)
        };
        let item = folded.then(|| Item::Head(section.head.clone()));
        (item, line)
    }

    /// The model with its level fits beside a long title. In a search and in the other order,
    /// each row names its group instead.
    fn is_roomy(&self, cx: &Cx) -> bool {
        cx.width >= ROOMY && !self.by_time && !self.searches()
    }

    /// Cells that a title keeps before the words at its right give way. A longer one may be cut.
    pub(super) fn keeps(&self, cx: &Cx) -> usize {
        match cx.width {
            _ if self.is_roomy(cx) => 35,
            ..50 => 24,
            _ => 27,
        }
    }

    /// The rows with the titles. The same word of every row has the same place.
    fn titles(
        &self,
        draw: &Draw,
        sessions: &[&Session],
        spare: &mut usize,
    ) -> Vec<(Line, Option<Line>)> {
        let cx = draw.cx;
        // Continuations are never stops. Only scrolling and painting
        // need to agree on which titles use an extra row.
        if draw.layout == Layout::Stops || (draw.layout == Layout::Positions && *spare == 0) {
            return Vec::new();
        }
        #[cfg(test)]
        super::tests::TITLES.with(|n| n.update(|count| count + sessions.len()));
        let words = sessions
            .iter()
            .map(|s| self.title(draw, s, *spare > 0))
            .collect();
        let rows = fit::table(words, cx.width);
        let fit = |(session, mut row): (&&Session, Line)| {
            if !self.has_models(cx)
                && let Some(ultra) = tiles::ultra(session)
            {
                end_title(&mut row, ultra, cx.width);
            }
            let Some(at) = row.left.iter().position(is_title) else {
                return (row, None);
            };
            let width = row.left[at].width();
            if !self.searches() && session.title.width() <= width {
                return (row, None);
            }
            let title = if self.searches() {
                self.searched(Marked::default(), session, &session.title, Text::Title)
            } else {
                Marked::default().plain(&session.title)
            };
            let next = if *spare > 0 && self.told_rows(draw, session) == 0 {
                usize::from(cx.width.saturating_sub(2))
            } else {
                0
            };
            let (first, continuation) = title.title(Tone::Title, width, next);
            row.left.splice(at..=at, first);
            *spare -= usize::from(continuation.is_some());
            (row, continuation.map(tiles::row))
        };
        sessions.iter().zip(rows).map(fit).collect()
    }

    /// The preview beside the list has the model in full, so a tight row leaves it out and has
    /// a longer title.
    fn has_models(&self, cx: &Cx) -> bool {
        cx.beside.is_none() || self.is_roomy(cx)
    }

    fn title(&self, draw: &Draw, session: &Session, can_wrap: bool) -> (Vec<Token>, Vec<Token>) {
        let (home, cx) = (draw.home, draw.cx);
        let live = draw
            .live
            .get(session.id.as_str())
            .copied()
            .unwrap_or_default();
        // The sign opens the chapters, as the right arrow does. The rest of the row opens the
        // session.
        let sign = Token::of(tiles::sign_with(session, home, live)).cells(1);
        let sign = sign.tap(format!("chapters {}", session.id));
        // A short title leaves the cells that it doesn't need to the other words.
        let group = self.whereabouts(home, session).unwrap_or_default();
        // Reserve the sign, the age, their gaps, and at least eight title cells.
        let phone = can_wrap && cx.narrow();
        let limit = if phone {
            usize::from(cx.width.saturating_sub(17)).clamp(4, 12)
        } else {
            12
        };
        let mut badge = if draw.projects.contains(super::group(session)) {
            None
        } else {
            self.projects
                .name(session, home)
                .map(|name| tiles::project(name, limit))
        };
        let keep = if badge.is_some() && phone {
            usize::from(cx.width.saturating_sub(22)).clamp(8, 24)
        } else {
            self.keeps(cx)
        };
        // Use one column when the project is also the name of the group,
        // or when a closed session has only its project.
        let mut place = Token::new(Tone::Dim, group.as_str()).or(1, "");
        if let Some((tone, name)) =
            badge.take_if(|(_, name)| group.is_empty() || name.eq_ignore_ascii_case(&group))
        {
            place = Token::new(tone, if group.is_empty() { name } else { group }).or(7, "");
        }
        let badge = badge.map_or_else(Token::none, |(tone, name)| Token::new(tone, name).or(7, ""));
        let least = session.title.width().min(keep);
        let left = vec![sign, Token::title(Tone::Title, &*session.title, least)];
        let (tone, when) = match session.state {
            SessionState::WaitingForUsage { until: Some(at) } if at > cx.now => {
                (Tone::Dim, short(at, cx.now, cx.utc_offset))
            }
            _ => tiles::updated(session, live, cx),
        };
        let when = Token::new(tone, when).cells(4).ends();
        let model = if self.has_models(cx) {
            tiles::model_word(session, home)
        } else {
            Token::none()
        };
        // Ultra discloses the cost of the session and always keeps its place.
        let model = if crate::ends::apart(session.effort, session.ultra).1 {
            model
        } else {
            model.optional()
        };
        let [client, login] = tiles::login(session, home, cx);
        let right = vec![place, badge, client, login, model, when];
        (left, right)
    }

    /// Where a session is, when no name above it says so.
    pub(super) fn whereabouts(&self, home: &Home, session: &Session) -> Option<String> {
        match session.place {
            Place::Rex { .. } if self.by_time || self.searches() => {
                label(home, session).map(|name| cut(name, 12))
            }
            Place::Elsewhere if self.searches() => Some("Outside Rex".into()),
            _ => None,
        }
    }

    fn told_rows(&self, draw: &Draw, session: &Session) -> usize {
        if !self.told.contains(&session.id) {
            return 0;
        }
        draw.chapters.get(&session.id).len()
            + usize::from(super::attachment(draw.home, &session.id).is_some())
            + draw.inline.get(session.id.as_str()).map_or(0, Vec::len)
    }

    /// Each session is one stop, including any continuation of the title.
    fn session(
        &self,
        draw: &Draw,
        session: &Session,
        (mut line, continuation): (Line, Option<Line>),
        second: bool,
        rows: &mut Vec<Row>,
    ) {
        let id = &*session.id;
        let tap = (draw.layout == Layout::Paint).then(|| Tap(["open ", id].concat()));
        (line.key, line.tap) = (id.into(), tap.clone());
        rows.push((Some(Item::Session(id.into())), line));
        if let Some(mut more) = continuation {
            (more.key, more.tap) = (id.into(), tap.clone());
            rows.push((None, more));
        }
        if self.told_rows(draw, session) > 0 {
            if let Some(lines) = draw.inline.get(id) {
                for line in lines {
                    let line = Line {
                        key: id.into(),
                        indent: 2,
                        tap: tap.clone(),
                        ..line.clone()
                    };
                    rows.push((None, line));
                }
            }
            if let Some(card) = super::attachment(draw.home, id) {
                let action = if card.offer {
                    "Review view"
                } else {
                    "Open view"
                };
                let line = Line {
                    indent: 2,
                    tap: Some(Tap(format!("view {id}"))),
                    ..Line::new(
                        format!("{id}/view"),
                        vec![
                            Piece::new(Tone::Changed, action),
                            Piece::new(Tone::Dim, format!("  {}", card.title)),
                        ],
                    )
                };
                rows.push((Some(Item::View(id.into())), line));
            }
            self.chapter_rows(draw, session, rows);
        } else if second && draw.layout != Layout::Stops {
            let line = if draw.layout == Layout::Paint {
                self.second(draw, session)
            } else {
                Line::default()
            };
            let line = Line {
                key: id.into(),
                indent: 2,
                tap,
                ..line
            };
            rows.push((None, line));
        }
    }

    /// The row under the title: where the search found the session, or what goes on in it.
    fn second(&self, draw: &Draw, session: &Session) -> Line {
        let width = draw.cx.width.saturating_sub(2);
        match self.match_in(draw.chapters.get(&session.id), session) {
            Some(line) => Line::new("", line.pieces(Tone::Dim, usize::from(width))),
            None => {
                let live = draw.live.get(&*session.id).copied().unwrap_or_default();
                doing::line(session, live, draw.home, draw.cx, width)
            }
        }
    }

    /// Adds a text of a session to a line, with the letters that the search found.
    pub(super) fn searched(
        &self,
        line: Marked,
        session: &Session,
        text: &str,
        kind: Text,
    ) -> Marked {
        let found = self.found.get(&session.id);
        let how = found.map_or(How::Start, |found| found.how);
        line.searched(text, kind, &self.query, how)
    }

    /// The line that the search found, unless that is the title.
    pub(super) fn match_in(&self, chapters: &[&Chapter], session: &Session) -> Option<Marked> {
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

    /// The chapters, the current one first. In the whole list each one has all of its summary.
    /// Among the other parts it has one row, and the preview or the last row says more.
    fn chapter_rows(&self, draw: &Draw, session: &Session, rows: &mut Vec<Row>) {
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
            let id = chapter_key(chapter);
            let new = |indent: usize, left| Line {
                indent: u16::try_from(indent).unwrap_or(u16::MAX),
                tap: Some(Tap(format!("open {}", session.id))),
                ..Line::new(&*id, left)
            };
            let number = format!("{:>digits$}  ", chapter.number);
            let mut head = vec![Piece::new(Tone::Dim, number)];
            let mut summary = wrap(&chapter.summary, room - column, 0);
            summary.retain(|text| !text.is_empty());
            if !self.open {
                summary = match summary.len() {
                    _ if column == 0 => Vec::new(),
                    0 | 1 => summary,
                    _ => vec![cut(&chapter.summary, room - column)],
                };
            }
            let mut summary = summary.into_iter();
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
}

/// The Sessions heading already names Vapor's own group. Keep any custom name.
fn label<'a>(home: &'a Home, session: &Session) -> Option<&'a str> {
    let Some(group) = home.groups.iter().find(|g| g.id == super::group(session)) else {
        return Some("Rex");
    };
    let default = vapor_proto::home::OurGroup::Sessions;
    if group.ours && (group.name == default.name() || group.name == default.label()) {
        return None;
    }
    Some(&group.name)
}

/// A matching group heading can carry a single badge for all its rows.
fn project_tone(section: &Section, part: &Sessions, home: &Home) -> Option<Tone> {
    let name = part.projects.name(section.sessions.first()?, home)?;
    if !name.eq_ignore_ascii_case(section.name) {
        return None;
    }
    section
        .sessions
        .iter()
        .skip(1)
        .all(|s| {
            part.projects
                .name(s, home)
                .is_some_and(|n| name.eq_ignore_ascii_case(n))
        })
        .then(|| tiles::project_color(name))
}

fn is_title(piece: &Piece) -> bool {
    matches!(piece, Piece::Text { tone, .. } if *tone == Tone::Title)
}

/// Puts a word that few rows have at the end of this row's title, which gives up the cells for
/// it. In a column of its own, the word would take them from the titles of all rows.
fn end_title(row: &mut Line, word: &str, width: u16) {
    let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
    let room = usize::from(width).saturating_sub(cells(&row.right) + 2);
    let Some(at) = row.left.iter().position(is_title) else {
        return;
    };
    let room = room.saturating_sub(cells(&row.left[..at]) + word.width());
    if let Piece::Text { text, .. } = &mut row.left[at] {
        *text = cut(text, room.saturating_sub(2));
        let gap = " ".repeat(room.saturating_sub(text.width()));
        row.left.push(Piece::new(Tone::Dim, gap + word));
    }
}

/// The key of a chapter's rows, from which [`Sessions::session_of`] finds the session again.
pub(super) fn chapter_key(chapter: &Chapter) -> String {
    format!("{}/{}", chapter.session, chapter.number)
}

/// The last row, which leads to the closed sessions.
pub(super) fn gone(home: &Home) -> Row {
    let count = home.recently_closed;
    let words = Token::new(Tone::Dim, format!("{count} closed in the last 7 days"));
    let words = words.gap(" ").or(1, format!("{count} closed"));
    let line = Line {
        key: format!("head {GONE}"),
        tap: Some(Tap(format!("head {GONE}"))),
        ..fit::line(vec![Token::new(Tone::Dim, "↺"), words], Vec::new(), 200)
    };
    (Some(Item::Head(GONE.into())), line)
}

/// The rows in view, from the first one of them on. A row at each end says how many sessions
/// are beyond it.
struct View {
    from: usize,
    to: usize,
}

impl View {
    /// They stay where they were, and move only as far as the marked row needs. A single row
    /// beyond an end is shown itself, because the row that counts it is no shorter.
    fn new(rows: &[Row], room: usize, top: usize) -> Self {
        let len = rows.len();
        if len <= room {
            return Self { from: 0, to: len };
        }
        let at = rows.iter().position(|(_, line)| line.marked);
        // The chapters that somebody opened come into view with their session.
        let end = at.map_or(0, |at| at + own(&rows[at..]));
        if room < 3 {
            let from = at.unwrap_or(top.min(len - 1));
            let to = end.clamp(from + 1, from + room);
            return Self { from, to };
        }
        let last = len + 1 - room;
        let view = |from: usize| match from {
            0 | 1 => Self {
                from: 0,
                to: room - 1,
            },
            from if from >= last => Self {
                from: last,
                to: len,
            },
            from => Self {
                from,
                to: from + room - 2,
            },
        };
        let same = view(top);
        match at {
            Some(at) if at < same.from => view(at),
            Some(at) if end > same.to => view((end + 2).saturating_sub(room).min(at)),
            _ => same,
        }
    }
}

/// How many of these rows belong to the first one, such as the chapters under a session.
fn own(rows: &[Row]) -> usize {
    let key = rows.first().map_or("", |(_, line)| &*line.key);
    let below = |line: &Line| match line.key.strip_prefix(key) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    };
    rows.iter().take_while(|(_, line)| below(line)).count()
}

/// Where the rows in view begin, for the next frame.
pub(super) fn top(rows: &[Row], room: usize, top: usize) -> usize {
    View::new(rows, room, top).from
}

/// The rows that fit, with the marked one among them.
pub(super) fn window(mut rows: Vec<Row>, room: usize, top: usize) -> Vec<Row> {
    let View { from, to } = View::new(&rows, room, top);
    let more = |sign: &str, beyond: &[Row]| {
        let items = beyond.iter().filter_map(|(item, _)| item.as_ref());
        let sessions = items.filter(|item| !matches!(item, Item::Chapter(..) | Item::View(_)));
        let words = format!("{sign} {} more", sessions.count());
        let line = Line::new(format!("more {sign}"), vec![Piece::new(Tone::Dim, words)]);
        let tap = Some(Tap("list".into()));
        (None, Line { tap, ..line })
    };
    // One of two rows has the session. The other one has its first chapter, or else counts the
    // sessions after it.
    let left = room.saturating_sub(to - from);
    let below = (to < rows.len() && left > 0).then(|| more("↓", &rows[to..]));
    let left = left - usize::from(below.is_some());
    let above = (from > 0 && left > 0).then(|| more("↑", &rows[..from]));
    rows.truncate(to);
    rows.drain(..from);
    above.into_iter().chain(rows).chain(below).collect()
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
