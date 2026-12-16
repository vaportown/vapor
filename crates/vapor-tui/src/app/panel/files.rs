// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The tab carries an opaque File ID. Only the local Files service can
//! resolve it. Never accept an on-disk path or an opener from the tab.

use super::{Control, Shared, TuiState};
use crate::{
    GraphicsMode,
    app::original::{Preview, Reading},
    document::Document,
    forum_panel::clean,
    ui::color,
};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use std::{cell::RefCell, sync::Arc};
use vapor_proto::surface;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Preview,
    Save,
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Music(super::music::Request),
    List { after: Option<String> },
    Read { id: String, action: Action },
}

pub enum Answer {
    Music(super::music::Track),
    List {
        rows: Vec<(String, String)>,
        next: Option<String>,
    },
    File {
        id: String,
        name: String,
        bytes: u64,
        text: Option<String>,
        png: Option<Preview>,
        can_open: bool,
    },
    Copied {
        id: String,
        notice: String,
    },
}

#[derive(Clone, Default)]
pub(super) struct Files {
    rows: Vec<(String, String)>,
    next: Option<String>,
    selected: usize,
    current: Option<String>,
    title: String,
    text: Option<Arc<Document>>,
    image: Option<Arc<Preview>>,
    reading: RefCell<Reading>,
    loaded: bool,
    failed: bool,
    can_open: bool,
    notice: Option<String>,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files").finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn request_file(&mut self, req: Request) {
        if matches!(self.pending.as_deref(), Some(super::Request::Set(_)))
            || matches!(self.next, Some(super::Request::Set(_)))
        {
            return;
        }
        self.pending = None;
        self.error = None;
        if let Request::Read {
            id,
            action: Action::Preview,
        } = &req
        {
            self.files = Files {
                current: Some(id.clone()),
                ..Default::default()
            };
        } else if matches!(req, Request::List { .. }) {
            self.files = Files::default();
        } else {
            self.files.notice = Some("Preparing copy…".into());
        }
        self.next = Some(super::Request::Files(req));
    }

    pub(super) fn file_key(&mut self, key: Key) -> bool {
        if self.files.failed && key == Key::Char('r') {
            self.show(self.selected);
            return true;
        }
        let files = &mut self.files;
        if let Some(id) = files.current.clone() {
            match key {
                Key::Esc => self.request_file(Request::List { after: None }),
                Key::Char('s' | 'o')
                    if files.loaded && (key == Key::Char('s') || files.can_open) =>
                {
                    if !matches!(self.pending.as_deref(), Some(super::Request::Files(_)))
                        && !matches!(self.next, Some(super::Request::Files(_)))
                    {
                        self.request_file(Request::Read {
                            id,
                            action: if key == Key::Char('o') {
                                Action::Open
                            } else {
                                Action::Save
                            },
                        });
                    }
                }
                _ => return files.reading.borrow_mut().key(key),
            }
        } else {
            match key {
                Key::Up => files.selected = files.selected.saturating_sub(1),
                Key::Down => {
                    files.selected = (files.selected + 1).min(files.rows.len().saturating_sub(1))
                }
                Key::Enter => {
                    if let Some((id, _)) = files.rows.get(files.selected) {
                        let id = id.clone();
                        self.request_file(Request::Read {
                            id,
                            action: Action::Preview,
                        });
                    }
                }
                Key::PageDown if files.next.is_some() => {
                    let next = files.next.clone();
                    self.request_file(Request::List { after: next });
                }
                Key::Home => self.request_file(Request::List { after: None }),
                _ => return false,
            }
        }
        true
    }
}

impl Files {
    pub(super) fn receive(&mut self, req: &Request, answer: Answer) -> bool {
        match (req, answer) {
            (Request::List { .. }, Answer::List { rows, next }) => {
                self.rows = rows;
                self.next = next;
            }
            (
                Request::Read {
                    id: asked,
                    action: Action::Preview,
                },
                Answer::File {
                    id,
                    name,
                    bytes,
                    text,
                    png,
                    can_open,
                },
            ) if id == *asked => {
                self.title = format!("{} · {} B", clean(&name, false), bytes);
                self.can_open = can_open;
                self.text = text.as_deref().map(|s| Arc::new(Document::read(s)));
                self.image = png.map(Arc::new);
            }
            (
                Request::Read {
                    id: asked,
                    action: Action::Save | Action::Open,
                },
                Answer::Copied { id, notice },
            ) if id == *asked => {
                self.notice = Some(clean(&notice, false));
            }
            _ => return false,
        }
        self.loaded = true;
        true
    }

    pub(super) fn unavailable() -> Self {
        Self {
            failed: true,
            ..Self::default()
        }
    }

    pub(super) fn draw(&self, state: &TuiState, frame: &mut Frame, mut body: Rect) {
        let muted = Style::new().fg(color(surface::MUTED));
        let accent = Style::new().fg(color(surface::ACCENT));
        if self.failed {
            state.panel_item(
                frame,
                body,
                Control::RetryFile,
                "File unavailable · r refresh",
                false,
            );
            return;
        }
        if !self.loaded {
            frame.render_widget(Line::styled("Opening Files…", muted), body);
            return;
        }
        if self.current.is_none() {
            if self.rows.is_empty() {
                frame.render_widget(Line::styled("No saved files", muted), body);
                return;
            }
            if self.next.is_some() && body.height > 1 {
                body.height -= 1;
                frame.render_widget(
                    Line::styled("PgDn more · Home first", muted),
                    Rect::new(body.x, body.bottom(), body.width, 1),
                );
            }
            let count = usize::from(body.height);
            let start = (self.selected + 1).saturating_sub(count);
            for (i, (id, name)) in self.rows.iter().enumerate().skip(start).take(count) {
                let row = Rect::new(body.x, body.y + (i - start) as u16, body.width, 1);
                state.panel_item(
                    frame,
                    row,
                    Control::File(id.clone()),
                    &clean(name, false),
                    i == self.selected,
                );
            }
            return;
        }
        frame.render_widget(Line::styled(self.title.as_str(), accent), body);
        if body.height < 2 {
            return;
        }
        body.y += 1;
        body.height -= 2;
        let y = body.bottom();
        if let Some(notice) = &self.notice {
            frame.render_widget(
                Line::styled(notice.as_str(), muted),
                Rect::new(body.x, y, body.width, 1),
            );
        } else {
            state.panel_item(
                frame,
                Rect::new(body.x, y, body.width.min(12), 1),
                Control::SaveFile,
                "s Save copy",
                false,
            );
            if self.can_open && body.width >= 24 {
                state.panel_item(
                    frame,
                    Rect::new(body.x + 12, y, 11, 1),
                    Control::OpenFile,
                    "o Open copy",
                    false,
                );
            }
        }
        if body.is_empty() {
            return;
        }
        if let Some(text) = self.text.as_deref() {
            self.reading.borrow_mut().draw(frame, body, text);
        } else if let Some(Preview::Image { width, height, .. }) = self.image.as_deref()
            && state.graphics_mode == GraphicsMode::KittyGraphics
        {
            let cols = (u32::from(body.height) * 2 * width / height).clamp(1, u32::from(body.width))
                as u16;
            let rows =
                (u32::from(cols) * height / (width * 2)).clamp(1, u32::from(body.height)) as u16;
            state.frame.borrow_mut().file = Some(Rect::new(body.x, body.y, cols, rows));
        } else {
            frame.render_widget(Line::styled("No inline preview", muted), body);
        }
    }
}

impl TuiState {
    pub(crate) fn file_overlay(&self) -> Option<String> {
        let rect = self.frame.borrow().file?;
        if !self.owns_panel() {
            return None;
        }
        self.panel.files.image.as_deref()?.overlay(rect)
    }
}
