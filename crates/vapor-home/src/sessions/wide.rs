// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sessions in a wide pane: a tile for each one, and more about one of them beside it.
//!
//! Which sessions there are, in which groups and order, is decided as in the list. The loop
//! moves the highlight, because only it knows which tiles stand beside each other.

use super::{GONE, Item, NONE, OUTSIDE, Section, Sessions, Show, open, rows};
use crate::find::Marked;
use crate::tiles;
use crate::view::{Code, Cx, Did, Group, Key, Line, Part, Piece, Tap, Tiles, Tone};
use std::cmp::Reverse;
use vapor_core::find::{At, Text};
use vapor_proto::home::{Chapter, Home, Session};

/// Before the name of a group, in its key. A session's key is its ID.
const HEAD: &str = "head ";
/// The last row, which leads to the closed sessions.
const RECENT: &str = "recent count";

// ---- What is on screen ----

impl Sessions {
    /// Every session under the name of its group.
    pub(super) fn wall(&self, home: &Home, cx: &Cx) -> Tiles {
        let sections = self.sections(home);
        let last = if self.can_fold() && home.recently_closed > 0 {
            Some(RECENT)
        } else {
            self.none(home).map(|_| NONE)
        };
        if sections.is_empty() && last.is_none() && !self.open {
            return Tiles::default();
        }
        let at = match &self.at {
            Item::Count => last.filter(|key| *key == NONE).map(Into::into),
            Item::Head(head) if head == GONE => Some(RECENT.into()),
            Item::Head(head) => Some(format!("{HEAD}{head}")),
            Item::Session(id) | Item::Chapter(id, _) => Some(id.clone()),
        };
        let last = last.map(|key| Group {
            items: vec![key.into()],
            list: true,
            last: !sections.is_empty(),
            ..Group::default()
        });
        Tiles {
            head: self.top(home, cx),
            groups: sections.iter().map(|s| self.group(s)).chain(last).collect(),
            at,
            low: sections.is_empty() || self.searches() || self.show == Show::Closed,
        }
    }

    /// The heading, and the search while it is open.
    fn top(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let head = self.head(home, cx).into_iter();
        let head = head.flat_map(|head| head.rows(cx.width, false, cx.focused));
        let field = self.open.then(|| self.field_rows(home, cx));
        let field = field.into_iter().flatten().map(|(_, line)| line);
        head.chain(field).collect()
    }

    fn group(&self, section: &Section) -> Group {
        Group {
            name: self.label(section),
            items: section.sessions.iter().map(|s| s.id.clone()).collect(),
            list: false,
            last: self.folded(&section.head),
        }
    }

    /// The name of a group above its sessions. The sessions outside Rex wait until there is
    /// room for them, so their name says how many they are and unfolds them.
    fn label(&self, section: &Section) -> Option<Line> {
        let mut name = section.name.to_owned();
        if self.folded(&section.head) {
            name = format!("{name}  {}", section.sessions.len());
        }
        let key = format!("{HEAD}{}", section.head);
        let name = Line {
            tap: (section.head == OUTSIDE).then(|| Tap(key.clone())),
            ..Line::new(key, vec![Piece::new(Tone::Dim, name)])
        };
        (!section.head.is_empty()).then_some(name)
    }

    pub(super) fn one(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if key == RECENT {
            return vec![rows::gone(home).1];
        }
        if key == NONE {
            return self.none(home).into_iter().collect();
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

    /// A session with the line in which the search found it.
    fn result(&self, session: &Session, home: &Home, cx: &Cx) -> Vec<Line> {
        let title = self.marks(session, &session.title, Text::Title, Tone::Title);
        let width = usize::from(cx.width).saturating_sub(2);
        let about = match self.match_in(&self.chapters_of(session, home), session) {
            Some(line) => line.rows(Tone::Dim, width, 2),
            None => tiles::subtitle(session, home, cx, 2, Tone::Dim),
        };
        let about = about.into_iter().map(tiles::row).collect();
        tiles::low(session, title, about, home, cx)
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
        let Some(session) = self.session_of(key, home) else {
            return Vec::new();
        };
        let recent = home.recent(&session.id);
        let chapters = self.chapters_of(session, home);
        // The chapter with the highlight has only its title in the list.
        let has_key = |chapter: &&Chapter| key == rows::chapter_key(chapter);
        let at = chapters.iter().position(has_key);
        let at = at.or_else(|| match self.found.get(&session.id)?.at {
            At::Chapter(n) => Some(n),
            At::Title | At::Summary => None,
        });
        let chapters = (&chapters[..], at.unwrap_or_default());
        let mark = |text: &str, kind, tone| self.marks(session, text, kind, tone);
        tiles::found(session, recent, chapters, home, cx, &mark)
    }
}

// ---- What the person does ----

impl Sessions {
    pub(super) fn stand_at(&mut self, key: &str) {
        self.at = match key.strip_prefix(HEAD) {
            Some(head) => Item::Head(head.into()),
            None if key == RECENT => Item::Head(GONE.into()),
            None if key == NONE => Item::Count,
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
            Code::Char('/') if plain && !self.open => self.start(home, cx),
            Code::Tab if plain => self.filter(self.next(home), home, cx),
            Code::Tab if key == sorts => self.reorder(home, cx),
            Code::Enter if plain => match self.at.clone() {
                Item::Session(id) | Item::Chapter(id, _) => return open(home, &id),
                Item::Head(head) => self.press_head(&head, home, cx),
                Item::Count => self.filter(Show::All, home, cx),
            },
            Code::Esc if plain => {
                if !self.back(home, cx) {
                    return Did::Pass;
                }
            }
            _ if self.open => return self.write(key, home, cx),
            _ => return Did::Pass,
        }
        Did::Done
    }
}

#[cfg(test)]
#[path = "wide_tests.rs"]
mod tests;
