// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Inspect a single verified Forum page. Navigation between pages belongs to
//! the panel, which keeps its own position and drops this view with the page.
use super::super::{App, Control, TuiState};
use super::{
    Cell, Frame, Key, Line, Rect, Style, ThreadPages, ThreadView, color, paint, scroll, surface,
};
use std::sync::Arc;

mod image;

#[derive(Clone, Debug)]
pub(super) struct Full {
    reading: ThreadView,
    source: ThreadView,
    show_source: bool,
    image: image::Image,
    height: Cell<usize>,
}

impl Full {
    fn active(&self) -> &ThreadView {
        if self.show_source {
            &self.source
        } else {
            &self.reading
        }
    }
}

impl TuiState {
    fn current_forum_page(&self) -> Option<&ThreadPages> {
        let forum = &self.panel.forum;
        if !forum.loaded
            || !self.panel_shortcuts()
            || self.panel.collapsed
            || self.panel.active()?.app != App::Forum
            || !self.panel_ready_for_reference()
            || self.panel.picker.is_some()
            || !matches!(
                self.panel.pending.as_deref(),
                None | Some(super::super::Request::Read(_) | super::super::Request::ForumImage(_))
            )
            || !matches!(
                self.panel.next,
                None | Some(super::super::Request::ForumImage(_))
            )
        {
            return None;
        }
        forum.find.visible_thread(forum.thread.as_ref())
    }

    pub(crate) fn reading_full_forum(&self) -> bool {
        self.current_forum_page()
            .is_some_and(|p| p.full.borrow().is_some())
    }

    pub(in crate::app::panel) fn full_forum_button(&self, frame: &mut Frame, row: Rect) {
        let label = " f Full";
        let width = label.len() as u16;
        let Some(page) = self.current_forum_page() else {
            return;
        };
        if row.width >= width && page.view.has_reading() {
            self.frame.borrow_mut().reader_confirmation = Arc::downgrade(&page.frame_id);
            self.panel_item(
                frame,
                Rect { width, ..row },
                Control::FullForum(Key::Char('f')),
                label,
                false,
            );
        }
    }

    pub(in crate::app::panel) fn open_full_forum(&mut self) {
        let Some(page) = self.current_forum_page() else {
            return;
        };
        if !self
            .frame
            .borrow()
            .reader_confirmation
            .upgrade()
            .is_some_and(|seen| Arc::ptr_eq(&seen, &page.frame_id))
        {
            return;
        }
        let mut source = page.view.clone();
        source.source = true;
        source.offset.set(0);
        *page.full.borrow_mut() = Some(Box::new(Full {
            reading: page.view.clone(),
            source,
            show_source: false,
            image: image::Image::default(),
            height: Cell::new(0),
        }));
        self.frame.borrow_mut().clear();
        self.drag = None;
        self.hover = None;
    }

    pub(crate) fn full_forum_key(&mut self, key: Key) {
        if key == Key::Char('q') {
            self.should_quit = true;
            return;
        }
        if self.forum_image_key(key) {
            return;
        }
        // Only the chip painted for the current reading can open the
        // temporary Links tab. Switching to source clears those targets.
        if matches!(key, Key::Char('l') | Key::F(7)) {
            self.follow_citation(key, None);
            return;
        }
        let Some(page) = self.current_forum_page() else {
            return;
        };
        if key == Key::Esc {
            page.full.take();
            self.frame.borrow_mut().clear();
            self.hover = None;
            return;
        }
        let mut full = page.full.borrow_mut();
        let Some(full) = full.as_mut() else { return };
        if key == Key::Tab {
            full.show_source = !full.show_source;
            self.frame.borrow_mut().clear();
            return;
        }
        let view = full.active();
        let height = full.height.get();
        let last = view.rows().saturating_sub(height);
        if let Some(pos) = scroll::position(key, view.offset.get(), last, height) {
            view.offset.set(pos);
        }
    }

    pub(crate) fn draw_full_forum(&self, frame: &mut Frame) -> bool {
        let Some(page) = self.current_forum_page() else {
            return false;
        };
        let full = page.full.borrow();
        let Some(full) = full.as_ref() else {
            return false;
        };
        let area = frame.area();
        if area.is_empty() || full.draw_image(self, frame) {
            return true;
        }
        let mut row = Rect { height: 1, ..area };
        let muted = Style::new().fg(color(surface::MUTED));
        if row.width >= 44 {
            frame.render_widget(Line::styled("Forum", muted), row);
            row.x += 7;
            row.width -= 7;
        }
        for (key, label) in [
            (Key::Esc, "Esc Back"),
            (
                Key::Tab,
                if full.show_source {
                    "Tab View"
                } else {
                    "Tab Source"
                },
            ),
            (Key::Char('q'), "q Quit"),
        ] {
            let width = (label.len() as u16).min(row.width);
            if width == 0 {
                break;
            }
            self.panel_item(
                frame,
                Rect { width, ..row },
                Control::FullForum(key),
                label,
                false,
            );
            row.x = row.x.saturating_add(width + 1);
            row.width = row.width.saturating_sub(width + 1);
        }
        let body = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        // spec[impl library.reader.open]
        let body = if full.show_source {
            body
        } else {
            let body = self.draw_citations(frame, body);
            full.image_bar(self, frame, body)
        };
        full.height.set(body.height.into());
        let view = full.active();
        paint(view, frame, body);
        if view.rows() > full.height.get() && row.width >= 2 {
            let hint = if row.width >= 9 {
                "↑↓ scroll"
            } else {
                "↑↓"
            };
            frame.render_widget(Line::styled(hint, muted), row);
        }
        true
    }
}
