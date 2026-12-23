// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sessions under their count, while the list is closed.
//!
//! They have the rows that the other parts leave free. With fewer of them, a session first loses
//! what it does, and then the names of the groups go. When that isn't enough either, some
//! sessions are out of view until the highlight comes to them, and the count says how many.
//! Without free rows, the count stands alone.

use super::{GONE, Item, Row, Sessions, count_open, open};
use crate::view::{Code, Cx, Did, Key, Line, Piece, Tap, Tone};
use vapor_proto::home::Home;

/// Rows for each session, and whether the groups stand apart. The first form that fits is on
/// screen. Only a session that starts or ends changes it, so nothing moves without a reason.
const FORMS: [(usize, bool); 4] = [(2, true), (2, false), (1, true), (1, false)];
/// With room for fewer sessions than this, the count says more.
const FEW: usize = 3;

impl Sessions {
    /// The count and everything that the highlight can reach under it. [`Self::page`] leaves
    /// what fits.
    pub(super) fn short(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        let Some(count) = count_open(home) else {
            if home.recently_closed == 0 {
                return Vec::new();
            }
            let words = format!("{} closed", home.recently_closed);
            let mut line = Line::new("count", vec![Piece::new(Tone::Dim, words)]);
            line.tap = Some(Tap("list".into()));
            return vec![(Some(Item::Count), line)];
        };
        let mut line = Line::new("count", vec![Piece::new(Tone::Text, &*count)]);
        line.tap = Some(Tap("list".into()));
        let mut rows = vec![(Some(Item::Count), line)];
        let room = usize::from(cx.room.unwrap_or_default());
        if room <= FEW {
            return rows;
        }
        rows[0].1.right = self.order(count.len(), cx);

        let sections = self.sections(home);
        // The sessions outside Rex are named only, unless there are no others.
        let others = sections.iter().any(|section| !self.waits(section));
        let (last, groups): (Vec<_>, Vec<_>) = sections
            .iter()
            .partition(|section| self.waits(section) && (others || section.head == GONE));
        let sessions: usize = groups.iter().map(|group| group.sessions.len()).sum();
        let names = groups.iter().filter_map(|group| self.name(group)).count();
        let form = FORMS.into_iter().find(|(each, apart)| {
            let blank = if *apart { groups.len() } else { 0 };
            1 + names + blank + each * sessions <= room
        });
        let (each, apart) = form.unwrap_or((1, false));
        let blank = |rows: &mut Vec<Row>| rows.extend(apart.then(|| (None, Line::blank())));
        let draw = self.draw(&sections, Some(each), home, cx);
        for group in groups {
            blank(&mut rows);
            let name = self.name(group).filter(|_| form.is_some());
            rows.extend(name.map(|name| (None, name)));
            for session in &group.sessions {
                self.session(&draw, session, (false, false), &mut rows);
            }
        }
        let fits = rows.len() + usize::from(apart) + last.len() <= room;
        if form.is_some() && fits && !last.is_empty() {
            blank(&mut rows);
            for group in last {
                let name = self.name(group);
                rows.extend(name.map(|name| (Some(Item::Head(group.head.clone())), name)));
            }
        }
        rows
    }

    /// The rows that fit. The others come page by page, with the highlight.
    pub(super) fn page(&self, mut rows: Vec<Row>, cx: &Cx) -> Vec<Row> {
        let all = rows.len().saturating_sub(1);
        let room = usize::from(cx.room.unwrap_or_default()).saturating_sub(1);
        if all <= room {
            return rows;
        }
        let under = rows.iter().skip(1);
        let at = under
            .map(|(item, _)| item.as_ref())
            .position(|item| item == Some(&self.at));
        let above = (at.unwrap_or_default() / room * room).min(all - room);
        let below = all - room - above;
        rows.truncate(1 + above + room);
        rows.drain(1..1 + above);
        let count = &mut rows[0].1;
        let words = match (above, below) {
            (0, _) => format!(", {below} more below"),
            (_, 0) => format!(", {above} more above"),
            _ => format!(", {above} above, {below} below"),
        };
        count.left.push(Piece::new(Tone::Dim, words));
        count.right = self.order(count.left.iter().map(Piece::width).sum(), cx);
        rows
    }

    /// Letters belong to the prompt, and the last row leads to the next part.
    pub(super) fn press_short(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let items = self.items(home, cx);
        let at = items.iter().position(|item| *item == self.at);
        let at = at.unwrap_or_default();
        let Some(item) = items.get(at).filter(|_| key == Key::plain(key.code)) else {
            return Did::Pass;
        };
        match (key.code, item) {
            (Code::Enter | Code::Right, Item::Count) => self.start(home, cx),
            (Code::Enter, Item::Session(id)) => return open(home, id),
            (Code::Enter, Item::Head(head)) => self.only(head, home, cx),
            (Code::Up, _) if at > 0 => self.go(at - 1, &items),
            (Code::Down, _) if at + 1 < items.len() => self.go(at + 1, &items),
            _ => return Did::Pass,
        }
        Did::Done
    }
}

#[cfg(test)]
#[path = "short_tests.rs"]
mod tests;
