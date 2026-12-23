// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sessions in a wide pane: a tile for each one, and more about one of them beside it.
//!
//! Which sessions there are, in which groups and order, is decided as in the list. The loop
//! moves the highlight, because only it knows which tiles stand beside each other.

use super::{
    GONE, Item, OFF, OUTSIDE, Section, Sessions, Show, YES, group_name, in_rex, means, open,
    turn_on,
};
use crate::find::Marked;
use crate::tiles;
use crate::view::{Code, Cx, Did, Group, Key, Line, Piece, Tap, Tiles, Tone, cut, wrap};
use std::cmp::Reverse;
use vapor_core::find::{At, CLOSED, Text};
use vapor_proto::home::{Chapter, Home, Session, Summaries};

/// Before the name of a group, in its key. A session's key is its ID.
const HEAD: &str = "head ";
/// The key of the offer to write summaries.
const OFFER: &str = "offer";

// ---- What is on screen ----

impl Sessions {
    /// Every session under the name of its group.
    pub(super) fn wall(&self, home: &Home, cx: &Cx) -> Tiles {
        let sections = self.sections(home);
        if sections.is_empty() && !self.open {
            return Tiles::default();
        }
        let mut groups: Vec<_> = sections.iter().map(|s| self.group(s)).collect();
        if home.summaries == Summaries::NotAsked && self.can_fold() {
            groups.push(Group {
                items: vec![OFFER.into()],
                ..Group::default()
            });
        }
        let at = match &self.at {
            Item::Count => None,
            Item::Head(head) => Some(format!("{HEAD}{head}")),
            Item::Session(id) | Item::Chapter(id, _) => Some(id.clone()),
            Item::Offer => Some(OFFER.into()),
        };
        Tiles {
            head: self.top(home, cx),
            groups,
            at,
            low: self.searches() || self.show == Show::Closed,
        }
    }

    /// The count, and the search while it is open.
    fn top(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let rows = self.header(home, cx).into_iter();
        let mut rows: Vec<_> = rows.map(|(_, line)| line).collect();
        if !self.open {
            rows.truncate(1);
            let find = [
                Piece::tap(Tone::Dim, "Find", "find"),
                Piece::new(Tone::Dim, "   "),
            ];
            rows[0].right.splice(0..0, find);
        }
        rows
    }

    /// The sessions that nobody works with can wait until there is room for them.
    fn group(&self, section: &Section) -> Group {
        let waits = self.can_fold() && [OUTSIDE, GONE].contains(&&*section.head);
        let mut name = section.name.to_owned();
        let count = section.sessions.len();
        // Only the newest closed ones are here, so nobody knows how many there are.
        if waits && count < CLOSED {
            name = format!("{name}  {count}");
        }
        let key = format!("{HEAD}{}", section.head);
        let name = Line {
            tap: waits.then(|| Tap(key.clone())),
            ..Line::new(key, vec![Piece::new(Tone::Dim, name)])
        };
        Group {
            name: (!section.head.is_empty()).then_some(name),
            items: section.sessions.iter().map(|s| s.id.clone()).collect(),
            list: waits && section.head == GONE,
            last: waits,
        }
    }

    pub(super) fn one(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if key == OFFER {
            return offer(cx);
        }
        let Some(session) = self.all(home).find(|session| session.id == key) else {
            return Vec::new();
        };
        let mut rows = if self.searches() {
            self.result(session, home, cx)
        } else {
            tiles::tile(session, home.recent(key), home, cx)
        };
        // In this order the groups don't stand together, so nothing else names them.
        if self.by_time
            && in_rex(session)
            && let Some(title) = rows.first_mut()
        {
            let name = cut(group_name(home, session), 12);
            let name = Piece::new(Tone::Dim, format!("{name}   "));
            title.right.insert(0, name);
        }
        rows
    }

    /// A session with the line in which the search found it.
    fn result(&self, session: &Session, home: &Home, cx: &Cx) -> Vec<Line> {
        let title = self.marks(session, &session.title, Text::Title, Tone::Title);
        let line = self.match_in(&self.chapters_of(session, home), session);
        let line = line.unwrap_or_else(|| {
            let doing = tiles::doing(session, home, cx);
            Marked::default().plain(&doing)
        });
        let width = usize::from(cx.width).saturating_sub(2);
        tiles::low(session, title, line.rows(Tone::Dim, width, 2), cx)
    }

    /// A text of a session, with the letters that the search found.
    fn marks(&self, session: &Session, text: &str, kind: Text, tone: Tone) -> Vec<Piece> {
        let line = self.searched(Marked::default(), session, text, kind);
        line.pieces(tone, usize::MAX)
    }

    /// The chapters of one session, the current one first.
    fn chapters_of<'a>(&'a self, session: &Session, home: &'a Home) -> Vec<&'a Chapter> {
        let all = home.chapters.iter().chain(&self.closed_chapters);
        let mut chapters: Vec<_> = all.filter(|c| c.session == session.id).collect();
        chapters.sort_by_key(|chapter| Reverse(chapter.number));
        chapters
    }

    /// The session that a row is about. In the list, a chapter has its number behind the ID.
    pub(super) fn session_of<'a>(&'a self, key: &str, home: &'a Home) -> Option<&'a Session> {
        let named = |id: &str| self.all(home).find(|session| session.id == id);
        named(key).or_else(|| named(key.rsplit_once('/')?.0))
    }

    pub(super) fn more(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if key == OFFER && cx.tiles {
            return in_full(home, cx);
        }
        let Some(session) = self.session_of(key, home) else {
            return Vec::new();
        };
        let recent = home.recent(&session.id);
        let chapters = self.chapters_of(session, home);
        let at = match self.found.get(&session.id).map(|found| found.at) {
            Some(At::Chapter(n)) => n,
            Some(At::Title | At::Summary) => 0,
            None => return tiles::preview(session, recent, &chapters, home, cx),
        };
        let mark = |text: &str, kind, tone| self.marks(session, text, kind, tone);
        tiles::found(session, recent, (&chapters[..], at), home, cx, &mark)
    }
}

fn row(text: String, tone: Tone) -> Line {
    Line {
        indent: 2,
        tap: Some(Tap(OFFER.into())),
        ..Line::new(OFFER, vec![Piece::new(tone, text)])
    }
}

/// The offer to write summaries, as the last tile. The preview says what a yes means.
fn offer(cx: &Cx) -> Vec<Line> {
    let width = usize::from(cx.width).saturating_sub(2 + YES.len());
    let mut rows: Vec<_> = wrap(OFF, width, 0)
        .into_iter()
        .take(cx.rows.into())
        .map(|text| Line {
            more: true,
            ..row(text, Tone::Dim)
        })
        .collect();
    if let Some(first) = rows.first_mut() {
        first.right = vec![Piece::new(Tone::Text, YES.trim())];
    }
    rows
}

/// What a yes means. It counts once all of this was in view.
fn in_full(home: &Home, cx: &Cx) -> Vec<Line> {
    let width = usize::from(cx.width).saturating_sub(2);
    let rows = wrap(&means(home), width, 0).into_iter();
    let mut rows: Vec<_> = rows
        .map(|text| Line {
            asks: true,
            ..row(text, Tone::Text)
        })
        .collect();
    let yes = Line {
        indent: 1,
        ..Line::new(OFFER, vec![Piece::tap(Tone::On, YES, "yes")])
    };
    rows.extend([Line::new(OFFER, Vec::new()), yes]);
    rows
}

// ---- What the person does ----

impl Sessions {
    pub(super) fn stand_at(&mut self, key: &str) {
        self.at = match key.strip_prefix(HEAD) {
            Some(head) => Item::Head(head.into()),
            None if key == OFFER => Item::Offer,
            None => Item::Session(key.into()),
        };
    }

    /// A key that doesn't move the highlight. A letter belongs to the prompt, unless the
    /// search is open.
    pub(super) fn press_wide(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let plain = key == Key::plain(key.code);
        let sorts = Key {
            shift: true,
            ..Key::plain(Code::Tab)
        };
        match key.code {
            Code::Char('f') if key.ctrl && !key.alt => {
                if !self.open {
                    self.start(home, cx);
                }
            }
            Code::Tab if plain => self.filter(self.next(home), home, cx),
            Code::Tab if key == sorts => self.by_time = !self.by_time,
            Code::Enter if plain => match self.at.clone() {
                Item::Session(id) | Item::Chapter(id, _) => return open(home, &id),
                Item::Head(head) => self.only(&head, home, cx),
                Item::Offer => return turn_on(),
                Item::Count => {}
            },
            Code::Esc if plain && self.open => self.close(cx),
            _ if self.open => return self.write(key, home, cx),
            _ => return Did::Pass,
        }
        Did::Done
    }

    /// Shows only some of the sessions. Esc ends that together with the search.
    pub(super) fn filter(&mut self, show: Show, home: &Home, cx: &Cx) {
        if !self.open {
            self.start(home, cx);
        }
        self.show = show;
    }

    /// Shows a group that had no room beside the others.
    pub(super) fn only(&mut self, head: &str, home: &Home, cx: &Cx) {
        let show = if head == GONE {
            Show::Closed
        } else {
            Show::Outside
        };
        self.filter(show, home, cx);
    }
}

#[cfg(test)]
#[path = "wide_tests.rs"]
mod tests;
