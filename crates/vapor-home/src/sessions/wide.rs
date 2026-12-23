// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sessions in a wide pane: a tile for each one, and more about one of them beside it.
//!
//! Which sessions there are, in which groups and order, is decided as in the list. The loop
//! moves the highlight, because only it knows which tiles stand beside each other.

use super::{GONE, Item, OFF, OUTSIDE, Section, Sessions, Show, YES, means, open};
use crate::find::Marked;
use crate::tiles;
use crate::view::{Code, Cx, Did, Group, Key, Line, Piece, Tap, Tiles, Tone, wrap};
use std::cmp::Reverse;
use vapor_core::find::{At, CLOSED, Text};
use vapor_proto::home::{Chapter, Home, Session};

/// Before the name of a group, in its key. A session's key is its ID.
const HEAD: &str = "head ";
/// The key of the offer to write summaries.
const OFFER: &str = "offer";
/// A single selectable row when the last open session has closed.
const RECENT: &str = "recent count";

// ---- What is on screen ----

impl Sessions {
    /// Every session under the name of its group.
    pub(super) fn wall(&self, home: &Home, cx: &Cx) -> Tiles {
        if !self.open && !super::has_open(home) {
            if home.recently_closed == 0 {
                return Tiles::default();
            }
            return Tiles {
                groups: vec![Group {
                    items: vec![RECENT.into()],
                    list: true,
                    ..Group::default()
                }],
                low: true,
                ..Tiles::default()
            };
        }
        let sections = self.sections(home);
        if sections.is_empty() && !self.open {
            return Tiles::default();
        }
        let mut groups: Vec<_> = sections.iter().map(|s| self.group(s)).collect();
        if self.offers(home) {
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
        let rows = rows.map(|(_, line)| line);
        rows.take(if self.open { usize::MAX } else { 1 }).collect()
    }

    fn group(&self, section: &Section) -> Group {
        let waits = self.waits(section);
        Group {
            name: self.name(section),
            items: section.sessions.iter().map(|s| s.id.clone()).collect(),
            list: waits && section.head == GONE,
            last: waits,
        }
    }

    /// Nobody works with these sessions, so they can wait until there is room for them.
    pub(super) fn waits(&self, section: &Section) -> bool {
        self.can_fold() && [OUTSIDE, GONE].contains(&&*section.head)
    }

    /// The name of a group above its sessions. One that may stand alone says how many they are,
    /// and leads to them.
    pub(super) fn name(&self, section: &Section) -> Option<Line> {
        let waits = self.waits(section);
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
        (!section.head.is_empty()).then_some(name)
    }

    pub(super) fn one(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if key == RECENT {
            return self
                .short(home, cx)
                .into_iter()
                .map(|(_, line)| line)
                .collect();
        }
        if key == OFFER {
            return self.offer_tile(cx);
        }
        let Some(session) = self.all(home).find(|session| session.id == key) else {
            return Vec::new();
        };
        let mut rows = if self.searches() {
            self.result(session, home, cx)
        } else {
            tiles::tile(session, home.recent(key), home, cx)
        };
        let name = self.whereabouts(home, session);
        if let Some((name, title)) = name.zip(rows.first_mut()) {
            let name = Piece::new(Tone::Dim, format!("{name}   "));
            title.right.insert(0, name);
        }
        rows
    }

    /// The offer to write summaries, as the last tile. The preview says what a yes means.
    fn offer_tile(&self, cx: &Cx) -> Vec<Line> {
        let width = usize::from(cx.width).saturating_sub(2 + YES.len());
        let mut rows: Vec<_> = wrap(OFF, width, 0)
            .into_iter()
            .take(cx.rows.into())
            .map(|text| Line {
                more: self.explains(),
                ..row(text, Tone::Dim)
            })
            .collect();
        if let Some(first) = rows.first_mut() {
            first.right = vec![Piece::new(Tone::Text, YES.trim())];
        }
        rows
    }

    /// A session with the line in which the search found it.
    fn result(&self, session: &Session, home: &Home, cx: &Cx) -> Vec<Line> {
        let title = self.marks(session, &session.title, Text::Title, Tone::Title);
        let width = usize::from(cx.width).saturating_sub(2);
        let about = match self.match_in(&self.chapters_of(session, home), session) {
            Some(line) => line.rows(Tone::Dim, width, 2),
            None => tiles::subtitle(session, home, cx, 2, Tone::Dim),
        };
        tiles::low(session, title, about, cx)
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
        if key == OFFER && cx.tiles && self.explains() {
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
            None if key == RECENT => Item::Count,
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
            Code::Tab if key == sorts => self.reorder(home, cx),
            Code::Enter if plain => match self.at.clone() {
                Item::Session(id) | Item::Chapter(id, _) => return open(home, &id),
                Item::Head(head) => self.only(&head, home, cx),
                Item::Offer => return self.accept(),
                Item::Count if !self.open && home.recently_closed > 0 && !super::has_open(home) => {
                    self.start(home, cx)
                }
                Item::Count => {}
            },
            Code::Esc if plain && self.open => self.close(cx),
            _ if self.open => return self.write(key, home, cx),
            _ => return Did::Pass,
        }
        Did::Done
    }
}

#[cfg(test)]
#[path = "wide_tests.rs"]
mod tests;
