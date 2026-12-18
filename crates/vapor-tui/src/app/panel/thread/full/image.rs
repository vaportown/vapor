// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Explicit per-image review. Returning to the page discards the pixels.
//! An earlier visit cannot confirm or satisfy a new preview of the same file.

use super::{Control, Frame, Full, Key, Line, Rect, Style, TuiState, color, scroll, surface};
use crate::{
    app::{
        original::Preview,
        panel::{Answer, Request, illustration::Query},
    },
    document::row_starts,
    graphics::Overlay,
};
use std::{cell::Cell, sync::Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Page,
    Review,
    Loading,
    Open,
    Failed,
}

#[derive(Clone, Default)]
pub(super) struct Image {
    index: usize,
    phase: Phase,
    token: Arc<()>,
    preview: Option<Arc<Preview>>,
    offset: Cell<usize>,
    rows: Cell<(usize, usize)>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl Image {
    fn show(&mut self, phase: Phase) {
        self.phase = phase;
        self.token = Arc::new(());
        self.preview = None;
        self.offset.set(0);
        self.rows.set((0, 0));
    }
}

enum Change {
    Back,
    Paint,
    Read(Box<Query>),
}

impl Full {
    fn image_action(&mut self, state: &TuiState, key: Key) -> Option<Change> {
        if self.show_source {
            return None;
        }
        let view = &mut self.image;
        let image = self.reading.images.get(view.index)?;
        let seen = state
            .frame
            .borrow()
            .reader_confirmation
            .upgrade()
            .is_some_and(|token| Arc::ptr_eq(&token, &view.token));
        match (view.phase, key) {
            (Phase::Page, Key::Char('i')) if seen => view.show(Phase::Review),
            (Phase::Page, Key::F(8)) if seen && self.reading.images.len() > 1 => {
                view.index = (view.index + 1) % self.reading.images.len();
                view.show(Phase::Page);
            }
            (Phase::Page, _) => return None,
            (_, Key::Esc | Key::Char('b')) => {
                view.show(Phase::Page);
                return Some(Change::Back);
            }
            (Phase::Failed, Key::Char('r')) if seen => view.show(Phase::Review),
            (Phase::Review, Key::Enter) if seen => {
                let source = state.panel.owner.as_ref().and_then(|o| o.session.as_ref());
                view.show(Phase::Loading);
                if let Some(query) =
                    source.and_then(|s| Query::new(s, image, Arc::clone(&view.token)))
                {
                    return Some(Change::Read(Box::new(query)));
                }
                view.show(Phase::Failed);
            }
            (Phase::Review, _) => {
                let (last, visible) = view.rows.get();
                if let Some(offset) = scroll::position(key, view.offset.get(), last, visible) {
                    view.offset.set(offset);
                }
            }
            _ => {}
        }
        Some(Change::Paint)
    }

    pub(super) fn image_bar(&self, state: &TuiState, frame: &mut Frame, mut area: Rect) -> Rect {
        let count = self.reading.images.len();
        let width = area.width;
        if count == 0 || area.height < 2 || width < 11 {
            return area;
        }
        let label = format!("i Image {}/{}", self.image.index + 1, count);
        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&self.image.token);
        state.panel_item(
            frame,
            Rect::new(area.x, area.y, 11, 1),
            Control::FullForum(Key::Char('i')),
            &label,
            false,
        );
        if count > 1 && width >= 15 {
            let next = if width >= 19 { "F8 next" } else { "F8" };
            let w = next.len() as u16;
            state.panel_item(
                frame,
                Rect::new(area.right() - w, area.y, w, 1),
                Control::FullForum(Key::F(8)),
                next,
                false,
            );
        }
        area.y += 1;
        area.height -= 1;
        area
    }

    pub(super) fn draw_image(&self, state: &TuiState, frame: &mut Frame) -> bool {
        let view = &self.image;
        if self.show_source || view.phase == Phase::Page {
            return false;
        }
        let Some(image) = self.reading.images.get(view.index) else {
            return false;
        };
        let area = frame.area();
        let row = |i| Rect::new(area.x, area.y + i, area.width, 1);
        let muted = Style::new().fg(color(surface::MUTED));
        state.panel_item(
            frame,
            Rect::new(area.x, area.y, area.width.min(8), 1),
            Control::FullForum(Key::Esc),
            "Esc Back",
            false,
        );
        if area.height < 2 {
            return true;
        }
        let position = format!("Image {}/{}", view.index + 1, self.reading.images.len());
        if area.width >= 19 {
            frame.render_widget(
                Line::styled(position, muted),
                Rect::new(area.x + 10, area.y, area.width - 10, 1),
            );
        }
        match view.phase {
            Phase::Review => {
                if area.width < 28 || area.height < 7 {
                    frame.render_widget(Line::from("Enlarge to review"), row(1));
                    return true;
                }
                frame.render_widget(Line::from("Read from this session?"), row(1));
                frame.render_widget(Line::from(format!("PNG · {} bytes", image.bytes)), row(2));
                frame.render_widget(Line::styled(&*image.file, muted), row(3));
                let details = format!("SHA256\n{}\n{}", image.sha256, image.alt);
                let starts = row_starts(&details, area.width as usize);
                let visible = usize::from(area.height - 5);
                let last = starts.len().saturating_sub(visible);
                let offset = view.offset.get().min(last);
                view.rows.set((last, visible));
                view.offset.set(offset);
                for (i, &start) in starts.iter().enumerate().skip(offset).take(visible) {
                    let end = starts.get(i + 1).copied().unwrap_or(details.len());
                    let text = details[start..end].trim_end_matches('\n');
                    let line = if start < details.len() - image.alt.len() {
                        Line::styled(text, muted)
                    } else {
                        Line::from(text)
                    };
                    frame.render_widget(line, row(4 + (i - offset) as u16));
                }
                if offset < last {
                    frame.render_widget(
                        Line::styled("↓ Review details", muted),
                        row(area.height - 1),
                    );
                } else {
                    state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&view.token);
                    state.panel_item(
                        frame,
                        Rect::new(area.x, area.bottom() - 1, 14, 1),
                        Control::FullForum(Key::Enter),
                        "Enter Read PNG",
                        false,
                    );
                }
            }
            Phase::Loading => frame.render_widget(Line::from("Reading image…"), row(1)),
            Phase::Failed => {
                frame.render_widget(Line::from("Image unavailable"), row(1));
                if area.height >= 3 && area.width >= 8 {
                    state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&view.token);
                    state.panel_item(
                        frame,
                        Rect::new(area.x, area.y + 2, 8, 1),
                        Control::FullForum(Key::Char('r')),
                        "r Review",
                        false,
                    );
                }
            }
            Phase::Open => {
                let starts = row_starts(&image.alt, area.width as usize);
                let rows = (starts.len() as u16).min((area.height / 3).max(1));
                for (i, &start) in starts.iter().take(rows as usize).enumerate() {
                    let end = starts.get(i + 1).copied().unwrap_or(image.alt.len());
                    frame.render_widget(Line::from(&image.alt[start..end]), row(1 + i as u16));
                }
                if area.height > rows + 1
                    && let Some(Preview::Image { pixels, .. }) = view.preview.as_deref()
                {
                    let body = Rect::new(
                        area.x,
                        area.y + 1 + rows,
                        area.width,
                        area.height - 1 - rows,
                    );
                    let dest = crate::canvas::fit(body, pixels.width(), pixels.height());
                    crate::canvas::draw_pixels(frame, dest, pixels, state.no_color);
                    state.frame.borrow_mut().file = Some(dest);
                }
            }
            Phase::Page => unreachable!(),
        }
        true
    }
}

impl TuiState {
    pub(super) fn forum_image_key(&mut self, key: Key) -> bool {
        let action = self
            .current_forum_page()
            .and_then(|p| p.full.borrow_mut().as_mut()?.image_action(self, key));
        match action {
            None => return false,
            Some(Change::Back) => {
                if matches!(self.panel.pending.as_deref(), Some(Request::ForumImage(_))) {
                    self.panel.pending = None;
                }
                if matches!(self.panel.next, Some(Request::ForumImage(_))) {
                    self.panel.next = None;
                }
            }
            Some(Change::Read(query)) => {
                self.panel.next = Some(Request::ForumImage(query));
            }
            Some(Change::Paint) => {}
        }
        self.frame.borrow_mut().clear();
        self.hover = None;
        true
    }

    pub(in crate::app::panel) fn finish_forum_image(&self, query: &Query, answer: Option<Answer>) {
        let Some(page) = self.current_forum_page() else {
            return;
        };
        let mut full = page.full.borrow_mut();
        let Some(full) = full.as_mut() else { return };
        let view = &mut full.image;
        if view.phase != Phase::Loading || !Arc::ptr_eq(&view.token, &query.visit) {
            return;
        }
        if let Some(Answer::ForumImage(answer)) = answer
            && Arc::ptr_eq(&answer.visit, &view.token)
        {
            view.show(Phase::Open);
            view.preview = Some(answer.preview);
        } else {
            view.show(Phase::Failed);
        }
        self.frame.borrow_mut().clear();
    }

    pub(crate) fn forum_image_overlay(&self, out: &mut Overlay) {
        if let Some(rect) = self.frame.borrow().file
            && let Some(page) = self.current_forum_page()
            && let Some(full) = page.full.borrow().as_ref()
            && let Some(Preview::Image { image, .. }) = full.image.preview.as_deref()
        {
            out.place(image, rect);
        }
    }
}
