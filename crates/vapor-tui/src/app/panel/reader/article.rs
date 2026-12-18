// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local editing of a saved article or one PDF page. A suggested edit still
//! goes through the separate, versioned comparison in review.rs.

use super::{Action, App, Control, Key, MAX_TEXT, Mods, Shared, Subject, TuiState, review::Link};
use crate::{compose::ComposerEdit, forum_panel::safe, ui::color};
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use serde_json::{Value, json};
use std::{cell::Cell, ops::Range, sync::Arc};
use unicode_width::UnicodeWidthStr;
use vapor_proto::surface;

#[derive(Clone)]
pub(super) struct Source {
    pub(super) item: Arc<Link>,
    page: usize,
    pages: usize,
    range: Range<usize>,
    token: Arc<()>,
}

// spec[impl library.reader.markdown]
impl Source {
    pub(super) fn read(value: &Value, page: usize, pages: usize) -> Option<Self> {
        let item = Link::read(value, true)?;
        let mut offset = 0;
        for (number, text) in item.markdown.split('\u{c}').enumerate() {
            let end = offset + text.len();
            if page == number {
                // Never edit a sanitised projection. Source editing needs the
                // literal characters and must leave other pages byte-exact.
                if !text.chars().all(|c| valid(c) || c == '\r') {
                    return None;
                }
                return Some(Self {
                    item,
                    page,
                    pages,
                    range: offset..end,
                    token: Arc::new(()),
                });
            }
            offset = end + 1;
        }
        None
    }

    fn heading(&self, message: &str, width: u16) -> String {
        let mut text = message.to_owned();
        if self.pages > 1 {
            let page = format!(" · p{}/{}", self.page + 1, self.pages);
            if text.width() + page.width() <= usize::from(width) {
                text.push_str(&page);
            }
        }
        if text.width() + 3 + self.item.title.width() <= usize::from(width) {
            text.push_str(" · ");
            text.push_str(&self.item.title);
        }
        text
    }

    pub(super) fn button(&self, state: &TuiState, frame: &mut Frame, area: Rect) {
        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&self.token);
        state.panel_item(
            frame,
            area,
            Control::EditLink,
            state.panel_hint("e Edit", "Edit"),
            false,
        );
    }
}

fn valid(c: char) -> bool {
    safe(c) || matches!(c, '\n' | '\t')
}

fn lines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Change {
    before: Arc<Link>,
    markdown: String,
    page: usize,
}

pub(super) enum Retry {
    Unchanged,
    Conflict,
}

impl Change {
    pub(super) fn post(&self, subject: &Subject, check: bool) -> (&'static str, Value) {
        let id = &self.before.id;
        if check {
            ("/v1/links/read", json!({"subject":subject,"id":id}))
        } else {
            (
                "/v1/links/edit",
                json!({
                    "subject":subject, "id":id, "revision":self.before.revision,
                    "edit":{"markdown":self.markdown}
                }),
            )
        }
    }

    // A write receipt and an independent reread must agree on the whole
    // article, including the adjacent PDF pages. No retry issues a write.
    pub(super) fn answer(&self, value: &Value, check: bool) -> Option<Result<usize, Retry>> {
        let saved = Link::read(value, true)?;
        let old = &self.before;
        if saved.id != old.id || saved.url != old.url || saved.format != old.format {
            return None;
        }
        if saved.revision == old.revision + 1
            && saved.title == old.title
            && saved.summary.is_empty()
            && saved.markdown == self.markdown
        {
            return Some(Ok(self.page));
        }
        if !check {
            return None;
        }
        if &saved == old {
            Some(Err(Retry::Unchanged))
        } else if saved.revision > old.revision {
            Some(Err(Retry::Conflict))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Edit,
    Save,
    Discard,
    Check,
    Conflict,
}

#[derive(Clone)]
pub(super) struct Draft {
    source: Source,
    text: String,
    editor: ComposerEdit,
    width: Cell<u16>,
    mode: Mode,
    token: Arc<()>,
}

impl TuiState {
    pub(in crate::app::panel) fn begin_link_edit(&mut self) {
        let panel = &mut self.panel;
        if panel.collapsed
            || panel.picker.is_some()
            || panel.changing_tabs()
            || panel.reader.editing()
            || panel.reader.busy
            || panel.pending.is_some()
            || panel.next.is_some()
            || !panel.active().is_some_and(|t| t.app == App::Links)
        {
            return;
        }
        let Some(source) = panel
            .reader
            .page
            .as_ref()
            .and_then(|page| page.source.as_ref())
        else {
            return;
        };
        if !self
            .frame
            .borrow()
            .reader_confirmation
            .upgrade()
            .is_some_and(|t| Arc::ptr_eq(&t, &source.token))
        {
            return;
        }
        let text = lines(&source.item.markdown[source.range.clone()]);
        panel.reader.editing = Some(super::Edit::Article(Box::new(Draft {
            source: source.clone(),
            editor: ComposerEdit::literal(&text),
            text,
            width: Cell::new(1),
            mode: Mode::Edit,
            token: Arc::new(()),
        })));
        panel.reader.notice = None;
        panel.focused = true;
    }
}

impl Draft {
    fn switch(&mut self, mode: Mode) {
        self.mode = mode;
        self.token = Arc::new(());
    }

    pub(super) fn bound(&self, key: Key) -> Option<&Arc<()>> {
        matches!(
            (self.mode, key),
            (Mode::Save, Key::Enter)
                | (Mode::Check | Mode::Conflict | Mode::Discard, Key::Char('d'))
        )
        .then_some(&self.token)
    }

    pub(super) fn shortcuts(&self) -> &'static [&'static str] {
        match self.mode {
            Mode::Edit => &["Ctrl+Z undo", "Ctrl+Y redo", "Ctrl+U clear"],
            Mode::Save | Mode::Conflict => &["PgUp PgDn scroll"],
            _ => &[],
        }
    }

    pub(super) fn await_check(&mut self) {
        self.switch(Mode::Check);
    }

    pub(super) fn recover(&mut self, retry: Retry) -> Option<&'static str> {
        match retry {
            Retry::Unchanged => {
                self.switch(Mode::Edit);
                Some("Not saved · draft kept")
            }
            Retry::Conflict => {
                self.switch(Mode::Conflict);
                None
            }
        }
    }

    fn capacity(&self) -> usize {
        MAX_TEXT - (self.source.item.markdown.len() - self.source.range.len())
    }

    fn changed(&self) -> bool {
        self.text != lines(&self.source.item.markdown[self.source.range.clone()])
    }

    pub(super) fn insert(&mut self, value: &str) -> Option<&'static str> {
        if self.mode != Mode::Edit {
            return None;
        }
        if value.len() > 2 * self.capacity() {
            return Some("Paste skipped · 1 MiB max");
        }
        let value = lines(value);
        if !value.chars().all(valid) {
            return Some("Paste skipped · controls");
        }
        if self.text.len().saturating_add(value.len()) > self.capacity()
            || !self.editor.insert(&mut self.text, &value)
        {
            return Some("Paste skipped · 1 MiB max");
        }
        None
    }

    fn change(&self) -> Arc<Change> {
        let mut markdown = self.source.item.markdown.clone();
        markdown.replace_range(self.source.range.clone(), &self.text);
        Arc::new(Change {
            before: self.source.item.clone(),
            markdown,
            page: self.source.page,
        })
    }
}

impl Draft {
    pub(super) fn draw(
        &self,
        state: &TuiState,
        frame: &mut Frame,
        body: Rect,
        busy: bool,
        notice: Option<&str>,
    ) {
        let line = |y| Rect::new(body.x, y, body.width, 1);
        let accent = Style::new().fg(color(surface::ACCENT));
        let heading = line(body.y);
        if body.width < 24 || body.height < 3 {
            frame.render_widget(Line::styled("Enlarge to edit", accent), heading);
            return;
        }
        if busy {
            let message = if self.mode == Mode::Check {
                "Checking saved text…"
            } else {
                "Saving…"
            };
            frame.render_widget(Line::styled(message, accent), heading);
            return;
        }
        let (title, left, right) = match self.mode {
            Mode::Edit => (
                notice.unwrap_or("Edit Markdown"),
                (Key::Char('s'), "Ctrl-S review"),
                Some((Key::Esc, "Esc cancel")),
            ),
            Mode::Save => (
                if self.source.item.summary.is_empty() {
                    "Review Markdown"
                } else {
                    "Save clears the summary"
                },
                (Key::Enter, "Enter save"),
                Some((Key::Esc, "Esc edit")),
            ),
            Mode::Discard => (
                "Discard changes?",
                (Key::Char('d'), "Ctrl-D discard"),
                Some((Key::Esc, "Esc edit")),
            ),
            Mode::Check => (
                "Save unconfirmed",
                (Key::Char('r'), "r Check"),
                Some((Key::Char('d'), "Ctrl-D discard")),
            ),
            Mode::Conflict => (
                "Link changed · draft",
                (Key::Char('d'), "Ctrl-D discard & reload"),
                None,
            ),
        };
        let title = if self.mode == Mode::Check {
            title.to_owned()
        } else {
            self.source.heading(title, body.width)
        };
        frame.render_widget(Line::styled(title, accent), heading);
        if self.mode != Mode::Check {
            let height = body.height - 2;
            let width = body.width;
            self.width.set(width);
            let view = self.editor.view(&self.text, width, height);
            for (y, ((text, tone), at)) in view
                .lines
                .into_iter()
                .zip(view.tones)
                .zip(view.source_offsets)
                .enumerate()
            {
                let start = at == 0 || self.text.as_bytes().get(at - 1) == Some(&b'\n');
                frame.render_widget(
                    crate::workspace::composer_line(text, tone, start),
                    line(body.y + 1 + y as u16),
                );
            }
            let (x, y) = view.caret;
            if self.mode == Mode::Edit && x < width && y < height {
                frame.set_cursor_position((body.x + x, body.y + 1 + y));
            }
        }
        let mut controls = line(body.bottom() - 1);
        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&self.token);
        controls.width = left.1.len() as u16;
        state.panel_item(frame, controls, Control::ReadKey(left.0), left.1, false);
        if let Some((key, label)) = right {
            controls.width = label.len() as u16;
            controls.x = body.right() - controls.width;
            state.panel_item(frame, controls, Control::ReadKey(key), label, false);
        }
    }
}

impl Shared {
    pub(super) fn link_edit_key(&mut self, key: Key, mods: Mods) {
        let r = &mut self.reader;
        let Some(super::Edit::Article(draft)) = r.editing.as_mut() else {
            return;
        };
        if r.busy {
            return;
        }
        r.notice = None;
        if (draft.mode == Mode::Edit && key == Key::Esc && !draft.changed())
            || (matches!(draft.mode, Mode::Check | Mode::Conflict | Mode::Discard)
                && key == Key::Char('d')
                && mods == Mods::CONTROL)
        {
            let id = draft.source.item.id.clone();
            let page = draft.source.page;
            r.editing = None;
            if r.page.is_none() {
                self.fetch(Action::Open(App::Links, id, page))
            }
            return;
        }
        match (draft.mode, key, mods) {
            (Mode::Save, Key::Enter, m) if m.is_empty() => {
                let change = draft.change();
                self.fetch(Action::EditArticle(change));
            }
            (Mode::Check, Key::Char('r'), m) if m.is_empty() => {
                let change = draft.change();
                self.fetch(Action::CheckArticle(change));
            }
            (Mode::Save | Mode::Discard, Key::Esc, _) => draft.switch(Mode::Edit),
            (Mode::Edit, Key::Esc, _) => draft.switch(Mode::Discard),
            (Mode::Edit, Key::Char('s'), Mods::CONTROL) => {
                if !draft.changed() {
                    r.notice = Some("No changes");
                } else if let Some(owner) = &self.owner {
                    // JSON escapes can exceed the wire limit for a valid 1 MiB document.
                    let query = super::Query {
                        subject: owner.subject.clone(),
                        action: Action::EditArticle(draft.change()),
                    };
                    if query.post().is_none() {
                        r.notice = Some("Too large to send");
                        return;
                    }
                    draft.switch(Mode::Save);
                }
            }
            (Mode::Edit, Key::Char('u'), Mods::CONTROL) => {
                let end = draft.text.len();
                draft.editor.remove_range(&mut draft.text, 0..end);
            }
            (Mode::Edit, Key::Enter, _) | (Mode::Edit, Key::Char('j'), Mods::CONTROL) => {
                r.notice = draft.insert("\n")
            }
            (Mode::Edit, Key::Char(c), m) if m.is_empty() || m == Mods::SHIFT => {
                r.notice = draft.insert(c.encode_utf8(&mut [0; 4]));
            }
            (Mode::Edit, _, _)
            | (
                Mode::Save | Mode::Conflict,
                Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown,
                _,
            ) => {
                draft
                    .editor
                    .key(&mut draft.text, key, mods, draft.width.get());
            }
            _ => {}
        }
    }
}
