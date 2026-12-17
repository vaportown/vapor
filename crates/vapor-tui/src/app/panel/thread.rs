// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A tab and a search result each keep their own thread and scroll position.
//! Keep only cursors for earlier pages. Returning requires a fresh host read.
use crate::{
    forum_thread::{Role, ThreadView},
    scroll,
    ui::color,
};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line, widgets::Paragraph};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};
use vapor_proto::{ForumPageCursor as Cursor, ViewNode, surface, valid_forum_post_id};

#[derive(Clone, Debug)]
pub(super) struct ThreadPages {
    pub id: String,
    view: ThreadView,
    pub(super) citations: super::citations::Citations,
    path: Vec<Option<Cursor>>,
    next: Option<Cursor>,
    painted: Cell<Option<(usize, usize)>>,
    frame_id: Arc<()>,
    full: RefCell<Option<Box<Full>>>,
}

mod full;
use full::Full;

pub(super) enum Step {
    Moved,
    Fetch(Option<Cursor>),
}

impl ThreadPages {
    pub fn receive(
        slot: &mut Option<Self>,
        id: &str,
        requested: Option<&Cursor>,
        node: ViewNode,
    ) -> bool {
        let old = slot.take();
        let ViewNode::ThreadView {
            thread_id,
            start,
            next,
            posts,
            title,
            ..
        } = node
        else {
            return false;
        };
        if id != thread_id
            || start.as_ref() != requested
            || requested.is_some_and(|c| posts.first().is_none_or(|post| post.id != c.post))
        {
            return false;
        }
        let mut path = Vec::new();
        let mut back = false;
        if let Some(previous) = old {
            if previous.id != thread_id {
                return false;
            }
            path = previous.path;
            if path.len() > 1 && path[path.len() - 2] == start {
                path.pop();
                back = true;
            } else if previous.next.is_none() || previous.next != start {
                return false;
            }
        }
        if !back {
            path.push(start.clone());
        }
        if let Some(next) = &next
            && (!valid_forum_post_id(&next.post)
                || posts.is_empty()
                || path
                    .iter()
                    .flatten()
                    .any(|c| c.post == next.post && c.offset >= next.offset))
        {
            return false;
        }
        let first = start.is_some_and(|c| c.offset > 0);
        let last = next.as_ref().is_some_and(|c| c.offset > 0);
        let view = ThreadView::new(&title, &posts, first, last);
        if back {
            view.offset.set(usize::MAX);
        }
        *slot = Some(Self {
            id: thread_id,
            view,
            citations: super::citations::Citations::new(&posts, first, last),
            path,
            next,
            painted: Cell::new(None),
            frame_id: Arc::new(()),
            full: RefCell::new(None),
        });
        true
    }

    pub fn step(&self, key: Key) -> Option<Step> {
        let current = self.view.offset.get();
        let (first, height) = self.painted.get().unwrap_or_default();
        let last = if height == 0 {
            usize::MAX
        } else {
            self.view.rows().saturating_sub(height)
        };
        let to = scroll::position(key, current, last, height)?;
        // Repeat and wheel events can arrive before the new edge has appeared.
        if height > 0 && current == first && to == current {
            match key {
                Key::Down | Key::PageDown if self.next.is_some() => {
                    return Some(Step::Fetch(self.next.clone()));
                }
                Key::Up | Key::PageUp if self.path.len() > 1 => {
                    return Some(Step::Fetch(self.path[self.path.len() - 2].clone()));
                }
                _ => {}
            }
        }
        self.view.offset.set(to);
        Some(Step::Moved)
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        mut area: Rect,
        jump: Option<&str>,
        waiting: bool,
        shortcuts: bool,
    ) {
        if area.is_empty() {
            self.painted.set(None);
            return;
        }
        let muted = Style::new().fg(color(surface::MUTED));
        let hint = match (self.path.len() > 1, self.next.is_some()) {
            _ if waiting => Some("Loading replies…"),
            (false, false) => None,
            _ if !shortcuts => Some("More replies"),
            (true, true) => Some("PgUp earlier · PgDn more"),
            (true, false) => Some("PgUp earlier"),
            (false, true) => Some("PgDn more"),
        };
        if area.height > 1
            && let Some(hint) = hint
        {
            area.height -= 1;
            frame.render_widget(
                Line::styled(hint, muted),
                Rect::new(area.x, area.bottom(), area.width, 1),
            );
        }
        if let Some(query) = jump {
            self.view.seek_first_post(area.width, query);
        }
        paint(&self.view, frame, area);
        self.painted
            .set(Some((self.view.offset.get(), area.height.into())));
    }
}

fn paint(view: &ThreadView, frame: &mut Frame, area: Rect) {
    let muted = Style::new().fg(color(surface::MUTED));
    let lines = view
        .visible(area.width, area.height)
        .into_iter()
        .map(|(role, line)| match role {
            Role::Title => line.style(Style::new().fg(color(surface::ACCENT))),
            Role::Author => line.style(muted),
            _ => line,
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), area);
}
