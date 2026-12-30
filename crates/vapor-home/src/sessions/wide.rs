// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The sessions in a wide pane: a tile for each one, and more about one of them beside it.
//!
//! Which sessions there are, in which groups and order, is decided as in the list. The loop
//! moves the highlight, because only it knows which tiles stand beside each other.

use super::{GONE, Item, NONE, OUTSIDE, Sessions, Show, open, rows};
use crate::find::Marked;
use crate::tiles;
use crate::view::{Code, Cx, Did, Group, Key, Line, Piece, Tap, Tiles, Tone};
use std::cmp::Reverse;
use vapor_core::find::{At, Text};
use vapor_proto::home::{Chapter, Home, Session};

/// Before the name of a group, in its key. A session's key is its ID.
const HEAD: &str = "head ";
/// The last row, which leads to the closed sessions.
const RECENT: &str = "recent count";

// ---- What is on screen ----

impl Sessions {
    pub(super) fn wall(&self, home: &Home, cx: &Cx) -> Tiles {
        let list = self.listed(home);
        let last = if self.has_history(home) {
            Some(RECENT)
        } else {
            self.none(home).map(|_| NONE)
        };
        let mut groups = Vec::new();
        let ids = |sessions: Vec<&Session>| sessions.into_iter().map(|s| s.id.clone()).collect();
        if !list.main.is_empty() {
            groups.push(Group {
                items: ids(list.main),
                ..Group::default()
            });
        }
        if !list.outside.is_empty() {
            // A session opened from Updates can be in the folded group.
            // Keep its tile in the grid while selected, without saving a new fold.
            let selected = cx.focused
                && matches!(&self.at, Item::Session(id) if list.outside.iter().any(|s| s.id == *id));
            let title = if self.outside_open {
                "Outside Rex".to_owned()
            } else {
                format!("Outside Rex  {}", list.outside.len())
            };
            let key = format!("{HEAD}{OUTSIDE}");
            groups.push(Group {
                name: Some(Line {
                    tap: Some(Tap(key.clone())),
                    ..Line::new(key, vec![Piece::new(Tone::Dim, title)])
                }),
                items: ids(list.outside),
                list: false,
                last: !self.outside_open && !selected,
            });
        }
        let empty = groups.is_empty();
        if let Some(key) = last {
            groups.push(Group {
                items: vec![key.into()],
                list: true,
                last: !empty,
                ..Group::default()
            });
        }
        if groups.is_empty() && !self.open {
            return Tiles::default();
        }
        let at = match &self.at {
            Item::Count => last.filter(|key| *key == NONE).map(Into::into),
            Item::Head(head) if head == GONE => Some(RECENT.into()),
            Item::Head(head) => Some(format!("{HEAD}{head}")),
            Item::Session(id) | Item::View(id) | Item::Chapter(id, _) => Some(id.clone()),
        };
        let field = self.open.then(|| self.field_rows(home, cx));
        let field = field.into_iter().flatten().map(|(_, line)| line);
        Tiles {
            field: field.collect(),
            groups,
            at,
            low: empty || self.searches() || self.show == Show::Closed,
        }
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
        let group = self.whereabouts(home, session);
        let labels = tiles::Labels {
            group: group.as_deref(),
            project: self.projects.name(session, home),
        };
        if !self.searches() {
            return tiles::in_group(session, home.recent(key), home, cx, labels);
        }
        let title = self.searched(Marked::default(), session, &session.title, Text::Title);
        let width = usize::from(cx.width).saturating_sub(2);
        let found = self.match_in(&self.chapters_of(session, home), session);
        let wrap = cx.rows > 1 + u16::from(found.is_some());
        let mut rows = tiles::label(session, title, home, cx, labels, Tone::Title, wrap);
        let room = usize::from(cx.rows).saturating_sub(rows.len()).min(2);
        match found {
            Some(line) => {
                let about = line.rows(Tone::Dim, width, room).into_iter();
                rows.extend(about.map(|(row, join)| tiles::row(row).joined(join)));
            }
            None => rows.extend(tiles::subtitle(session, home, cx, room, Tone::Dim)),
        }
        tiles::low(session, rows, cx)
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
        match key.code {
            Code::Char('f') if key.ctrl && !key.alt => {
                if !self.open {
                    self.start(home, cx);
                }
            }
            Code::Char('/') if plain && !self.open => self.start(home, cx),
            Code::Enter if plain => match self.at.clone() {
                Item::Session(id) | Item::Chapter(id, _) => return open(home, &id),
                Item::View(id) => return super::open_view(id),
                Item::Head(head) => self.press_head(&head, home, cx),
                Item::Count => self.show(Show::All, home, cx),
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
