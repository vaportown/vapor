// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] The page is a snapshot. A change in Home can invite a refresh,
//! but never moves a reply under the pointer or advances a read receipt.

use crate::fit::{self, Token};
use crate::view::{Line, Piece, Tap, Tone};
use crate::{markdown, tiles};
use vapor_proto::home::Secs;
use vapor_proto::home::replies::{Action, Item, Key, Page};

#[derive(Default)]
pub(crate) struct Inbox {
    pub page: Page,
    /// Each cursor opens one page. The first page has no cursor.
    pub trail: Vec<String>,
    pub selected: usize,
    pub unread: bool,
    pub detail: Option<Box<Item>>,
    pub pending: Option<(u64, Action)>,
    pub stopped: bool,
    pub mark_on_show: bool,
    pub shown: Option<u64>,
    pub changed: bool,
    pub note: Option<String>,
    pub top: usize,
    pub room: usize,
    pub total: usize,
    pub page_size: usize,
    cached: Option<(Key, u16, Vec<Line>)>,
}

impl Inbox {
    pub fn current(&self) -> Option<&Item> {
        self.detail.as_deref().or_else(|| {
            self.page
                .rows
                .get(self.selected)
                .filter(|i| !self.unread || !i.read)
        })
    }

    pub fn visible(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.page
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !self.unread || !row.read)
            .map(|(i, _)| i)
    }

    pub fn select(&mut self, delta: isize) {
        if self.detail.is_some() {
            self.top = self
                .top
                .saturating_add_signed(delta)
                .min(self.total.saturating_sub(self.room));
            return;
        }
        let rows = self.visible().collect::<Vec<_>>();
        let index = rows.partition_point(|&i| i < self.selected);
        let target = index
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        let next = rows.get(target).copied().unwrap_or_default();
        if self.selected != next && matches!(self.pending, Some((_, Action::Open { .. }))) {
            // A delayed Open must not revive when the person returns to this row.
            self.pending = None;
        }
        self.selected = next;
    }

    pub fn replace(&mut self, after: Option<String>, page: Page) {
        let key = self.current().map(|i| i.key.clone());
        if let Some(cursor) = after {
            if let Some(index) = self.trail.iter().position(|previous| *previous == cursor) {
                self.trail.truncate(index + 1);
            } else {
                self.trail.push(cursor);
            }
        } else {
            self.trail.clear();
        }
        self.selected = page
            .rows
            .iter()
            .position(|i| Some(&i.key) == key.as_ref())
            .unwrap_or_default();
        self.page = page;
        self.select(0);
    }

    pub fn mark(&mut self, key: &Key, revision: u64, read: bool) {
        for item in self.page.rows.iter_mut().chain(self.detail.as_deref_mut()) {
            if &item.key == key {
                item.revision = revision;
                item.read = read;
            }
        }
        if self.detail.is_none() {
            self.select(0);
        }
    }

    pub fn back(&mut self) {
        self.shown = None;
        self.detail = None;
        self.cached = None;
        self.top = 0;
        self.mark_on_show = false;
        self.select(0);
    }

    pub fn heading(&self, width: u16, requests: usize) -> Line {
        let mut right = Vec::new();
        if requests != 0 {
            right.push(
                Token::new(Tone::Caution, format!("Needs you {requests}"))
                    .or(4, "Needs you")
                    .tap("inbox.needs"),
            );
        }
        let count = self.page.rows.iter().filter(|i| !i.read).count();
        let mut left = vec![Token::new(Tone::Title, "‹ Replies").tap("inbox.back")];
        if self.detail.is_none() {
            left.push(
                Token::new(Tone::Dim, format!("{count} unread on this page"))
                    .or(1, format!("{count} unread"))
                    .or(5, ""),
            );
        }
        fit::line(left, right, width)
    }

    pub fn controls(&self, width: u16, session: bool) -> Line {
        let mut left = Vec::new();
        let mut right = Vec::new();
        if let Some(item) = &self.detail {
            left.push(mark_control(item));
            if session {
                right.push(
                    Token::new(Tone::Changed, "S Open session")
                        .or(1, "S Session")
                        .tap("inbox.session"),
                );
            }
        } else {
            let label = if self.unread { "U All" } else { "U Unread" };
            left.push(Token::new(Tone::Changed, label).tap("inbox.unread"));
            if !self.trail.is_empty() {
                left.push(
                    Token::new(Tone::Text, "← Newer")
                        .or(2, "←")
                        .tap("inbox.newer"),
                );
            }
            if self.page.next.is_some() {
                left.push(
                    Token::new(Tone::Text, "Older →")
                        .or(2, "→")
                        .tap("inbox.older"),
                );
            }
            let (tone, refresh) = if self.changed {
                (Tone::Changed, "Sessions changed · R Refresh")
            } else {
                (Tone::Text, "R Refresh")
            };
            right.push(
                Token::new(tone, refresh)
                    .or(1, "R Refresh")
                    .or(3, "R")
                    .tap("inbox.refresh"),
            );
        }
        fit::line(left, right, width)
    }

    pub fn footer(&self, width: u16) -> Line {
        let mut left = vec![
            Token::new(Tone::Text, "Esc Back")
                .or(3, "Esc")
                .tap("inbox.back"),
        ];
        let mut right = Vec::new();
        if self.detail.is_some() {
            if self.total > self.room {
                left.push(
                    Token::new(
                        Tone::Dim,
                        format!(
                            "{}–{} / {}",
                            self.top + 1,
                            (self.top + self.room).min(self.total),
                            self.total
                        ),
                    )
                    .or(1, ""),
                );
                right.extend([
                    Token::new(Tone::Text, "↑ Prev")
                        .or(2, "↑")
                        .tap("inbox.prev"),
                    Token::new(Tone::Text, "Next ↓")
                        .or(2, "↓")
                        .tap("inbox.next"),
                ]);
            }
        } else if let Some(item) = self.current() {
            left.push(mark_control(item));
            right.push(
                Token::new(Tone::Title, "Enter Open")
                    .or(2, "Open")
                    .tap("inbox.open"),
            );
        }
        fit::line(left, right, width)
    }

    pub fn status(&self) -> Option<(Tone, &str)> {
        if self.stopped {
            return Some((Tone::Caution, "The paste stopped halfway. Esc ends it."));
        }
        if let Some(note) = &self.note {
            return Some((Tone::Caution, note));
        }
        if let Some((_, action)) = &self.pending {
            return match action {
                Action::List { .. } => Some((Tone::Dim, "Loading replies…")),
                Action::Open { .. } => Some((Tone::Dim, "Opening reply…")),
                Action::Mark { .. } => None,
            };
        }
        if self.detail.is_none() && self.page.partial {
            return Some((Tone::Caution, "Some history is unavailable."));
        }
        None
    }

    pub fn lines(&mut self, width: u16, room: usize, now: Secs, offset: i32) -> Vec<Line> {
        self.room = room;
        if let Some(item) = self.detail.as_deref() {
            if !matches!(&self.cached, Some((key,w,_)) if *w == width && key == &item.key) {
                self.cached = Some((item.key.clone(), width, detail(item, width)));
            }
            let (_, _, lines) = self.cached.as_ref().unwrap();
            self.total = lines.len();
            self.top = self.top.min(self.total.saturating_sub(room));
            return lines.iter().skip(self.top).take(room).cloned().collect();
        }
        let rows = self.visible().collect::<Vec<_>>();
        if rows.is_empty() {
            if self.pending.is_some() || self.note.is_some() {
                return Vec::new();
            }
            let text = if self.unread {
                "No unread replies on this page."
            } else {
                "No completed replies in recent local sessions."
            };
            return Line::flow("empty", Tone::Dim, text, width.into());
        }
        // Repeat the project and session on every card, including at a page boundary.
        let height = room.clamp(1, 3);
        self.page_size = (room / height).max(1);
        // Keep one exchange together. Only spend a line on separation
        // when it won't push another reply off the screen.
        let displayed = rows.len().min(self.page_size);
        let spaced = displayed * (height + 1) <= room + 1;
        let pos = rows
            .iter()
            .position(|&i| i == self.selected)
            .unwrap_or_default();
        let start = pos
            .saturating_sub(self.page_size / 2)
            .min(rows.len().saturating_sub(self.page_size));
        let mut lines = Vec::new();
        for &index in rows.iter().skip(start).take(self.page_size) {
            if spaced && !lines.is_empty() {
                lines.push(Line::blank());
            }
            let item = &self.page.rows[index];
            let selected = self.selected == index;
            let key = format!("reply/{}/{}", item.key.session, item.key.id);
            let mut add = |mut line: Line, mark: bool| {
                line.tap = Some(Tap(format!("inbox.row/{index}")));
                line.key.clone_from(&key);
                line.marked = selected && mark;
                line.lit = selected;
                lines.push(line);
            };
            if height >= 2 {
                let (tone, name) = tiles::project(&item.project, usize::from(width / 3));
                let bullet = if item.read {
                    Token::new(Tone::Dim, "○")
                } else {
                    Token::new(Tone::Changed, "●")
                };
                let left = vec![
                    bullet,
                    Token::new(tone, name).gap(" "),
                    Token::title(Tone::Title, &item.title, 5).gap("  "),
                ];
                let right =
                    vec![Token::new(Tone::Dim, tiles::time(item.at, now, offset)).or(1, "")];
                add(fit::line(left, right, width), true);
            }
            if height >= 3 {
                add(excerpt("You", Tone::Dim, &item.prompt, width), false);
            }
            add(
                excerpt(
                    if height == 1 && !item.read {
                        "●"
                    } else if height >= 3 {
                        "  ↳"
                    } else {
                        "↳"
                    },
                    Tone::Text,
                    &item.answer,
                    width,
                ),
                height == 1,
            );
        }
        lines
    }
}

fn mark_control(item: &Item) -> Token {
    let label = if item.read {
        "M Mark unread"
    } else {
        "M Mark read"
    };
    let short = if item.read { "M Unread" } else { "M Read" };
    Token::new(Tone::Changed, label)
        .or(1, short)
        .or(4, "M")
        .tap("inbox.mark")
}

fn excerpt(prefix: &str, tone: Tone, value: &str, width: u16) -> Line {
    let words = markdown::plain(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    fit::line(
        vec![
            Token::new(Tone::Dim, prefix),
            Token::title(tone, words, 1).gap("  "),
        ],
        vec![],
        width,
    )
}

fn detail(item: &Item, width: u16) -> Vec<Line> {
    let (tone, name) = tiles::project(&item.project, usize::from(width / 3));
    let mut lines = vec![fit::line(
        vec![
            Token::new(tone, name),
            Token::title(Tone::Title, &item.title, 4),
        ],
        vec![],
        width,
    )];
    lines.push(Line::blank());
    lines.push(Line::new("question", vec![Piece::new(Tone::Title, "You")]));
    lines.extend(Line::flow(
        "question",
        Tone::Text,
        &item.prompt,
        width.into(),
    ));
    lines.push(Line::blank());
    lines.push(Line::new("reply", vec![Piece::new(Tone::Title, "Reply")]));
    for mut line in markdown::lines(&item.answer, width.into()) {
        line.key = "content".into();
        lines.push(line);
    }
    lines
}
