// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Rename the tab that was on screen. A lost save reply calls for a fresh
//! read. Only the person can replace a title they have just reviewed.

use super::*;
use crate::compose::ComposerEdit;
use crossterm::event::KeyModifiers as Mods;
use ratatui::widgets::Wrap;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Writing,
    Saving,
    Checking,
    Review,
}

#[derive(Clone, Default)]
pub(super) struct Title {
    text: String,
    edit: ComposerEdit,
    width: Cell<u16>,
    phase: Phase,
    error: Option<&'static str>,
}

impl std::fmt::Debug for Title {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Title").finish_non_exhaustive()
    }
}

impl Title {
    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Saving | Phase::Checking)
    }

    pub(super) fn append(&mut self, text: &str) {
        if self.busy() {
            return;
        }
        self.error = if text.len() > 256 || self.text.chars().count() + text.chars().count() > 64 {
            Some("Use up to 64 characters")
        } else if !text.chars().all(crate::forum_panel::safe)
            || crate::document::source_text(text) != text
        {
            Some("Use one line of text")
        } else {
            self.edit.insert(&mut self.text, text);
            None
        };
    }
}

impl Shared {
    /// receive() keeps the selected tab across moves and drops the editor
    /// if the id, app or target changes. Preserve host pins, focus and order.
    pub(super) fn check_title(&mut self) {
        let Some(mut title) = self.title.take() else {
            self.error = Some("Tab changed · choose again");
            return;
        };
        if self
            .active()
            .is_some_and(|tab| tab.title != title.text.trim())
        {
            title.phase = Phase::Review;
            self.title = Some(title);
        }
    }

    pub(super) fn check_saved_title(&mut self) {
        if let (Some(title), Some(owner)) = (&mut self.title, &self.owner) {
            title.phase = Phase::Checking;
            self.next = Some(Request::Read(owner.subject.clone()));
        }
    }
}

impl TuiState {
    pub(crate) fn editing_tabs(&self) -> bool {
        (self.panel.title.is_some() || self.panel.picker.is_some()) && self.panel_focused()
    }

    pub(crate) fn tab_shortcuts(&self) -> Option<&'static [&'static str]> {
        if let Some(title) = &self.panel.title {
            return Some(if title.busy() {
                &[]
            } else {
                &["←→ move", "Ctrl+Z undo", "Ctrl+Y redo"]
            });
        }
        if self.panel.panel.is_none() && self.panel.error.is_some() {
            return Some(&["r refresh", "Esc back"]);
        }
        self.proposal_shortcuts()
            .or_else(|| self.panel.empty().then_some(&["+ Apps", "Esc back"]))
    }

    pub(super) fn rename_control(&self) -> Option<Control> {
        if !self.panel_focused()
            || !self.can_suspend_panel()
            || self.viewing_note_library()
            || self.replying()
        {
            return None;
        }
        Some(Control::Rename(
            self.panel.active()?.id.clone(),
            self.panel.panel.as_ref()?.revision,
        ))
    }

    pub(in crate::app) fn visible_rename(&self) -> Option<Control> {
        self.rename_control().filter(|control| {
            self.frame
                .borrow()
                .contains(&WidgetId::Panel(control.clone()))
        })
    }

    pub(super) fn begin_title(&mut self, control: Control) {
        if self.visible_rename().as_ref() == Some(&control) {
            // Retire a background read started against this frame.
            self.panel.pending = None;
            self.panel.title = Some(Box::default());
            self.frame.borrow_mut().clear();
        }
    }

    pub(super) fn title_key(&mut self, key: Key, mods: Mods) {
        let Some(title) = self.panel.title.as_mut() else {
            return;
        };
        if title.busy() {
            return;
        }
        match key {
            Key::Esc if mods.is_empty() => self.panel.title = None,
            Key::Enter if mods.is_empty() => {
                if !self
                    .frame
                    .borrow()
                    .contains(&WidgetId::Panel(Control::TitleKey(Key::Enter)))
                {
                    return;
                }
                let name = title.text.trim().to_owned();
                if name.is_empty() {
                    title.error = Some("Type a title");
                    return;
                }
                title.error = None;
                title.phase = Phase::Saving;
                if self.panel.active().is_some_and(|tab| tab.title == name) {
                    self.panel.title = None;
                } else {
                    self.panel.edit(|panel, i| panel.tabs[i].title = name);
                }
            }
            Key::Char(c) if mods.is_empty() || mods == Mods::SHIFT => {
                title.append(c.encode_utf8(&mut [0; 4]));
                return;
            }
            Key::Enter | Key::Char('j') => return,
            _ => {
                if title
                    .edit
                    .key(&mut title.text, key, mods, title.width.get())
                {
                    title.error = None;
                }
                return;
            }
        }
        self.frame.borrow_mut().clear();
    }

    pub(super) fn title_area(&self, frame: &mut Frame, area: Rect, title: &Title) -> Rect {
        let Some(active) = self.panel.active() else {
            return area;
        };
        let review = title.phase == Phase::Review;
        let heading = if review {
            "Current title"
        } else {
            "Rename tab"
        };
        let current = clean(&active.title, false);
        let prompt = Paragraph::new(format!("{heading} · {current}")).wrap(Wrap { trim: false });
        let rows = prompt.line_count(area.width) as u16;
        // Leave room for the whole title before offering to replace it. Keep
        // the controls in place as the new title wraps or scrolls.
        let height = (rows + 4)
            .max(6)
            .min(area.height.saturating_sub(4).max(6))
            .min(area.height);
        let rect = Rect { height, ..area };
        let remaining = Rect {
            y: rect.bottom(),
            height: area.height - height,
            ..area
        };
        self.frame.borrow_mut().panel = Some(rect);
        let muted = Style::new().fg(color(surface::MUTED));
        let row = |y| Rect::new(rect.x, y, rect.width, 1);
        if title.busy() {
            let progress = if title.phase == Phase::Saving {
                "Saving title…"
            } else {
                "Checking title…"
            };
            frame.render_widget(Line::styled(progress, muted), row(rect.y));
            return remaining;
        }
        let limit = rect.height.saturating_sub(3);
        let shown = rows.min(limit);
        frame.render_widget(
            prompt,
            Rect {
                height: shown,
                ..rect
            },
        );
        let y = rect.y + shown + 1;
        let action_y = rect.bottom() - 1;
        let field = Rect::new(rect.x, y, rect.width, action_y - y);
        title.width.set(field.width);
        let view = title.edit.view(&title.text, field.width, field.height);
        for (i, line) in view.lines.iter().enumerate() {
            frame.render_widget(Line::raw(line.as_str()), row(y + i as u16));
        }
        frame.set_cursor_position((field.x + view.caret.0, field.y + view.caret.1));
        let save = if review {
            "Enter replace"
        } else {
            "Enter save"
        };
        let cancel = "Esc cancel";
        let fits = rect.width >= (save.len() + cancel.len() + 1) as u16 && rows == shown;
        let hint = if !fits {
            "Enlarge to save"
        } else {
            title.error.unwrap_or("New title · 64 characters max")
        };
        frame.render_widget(Line::styled(hint, muted), row(y - 1));
        if fits {
            self.panel_item(
                frame,
                Rect::new(rect.x, action_y, save.len() as u16, 1),
                Control::TitleKey(Key::Enter),
                save,
                false,
            );
        }
        self.panel_item(
            frame,
            Rect::new(
                rect.right() - cancel.len() as u16,
                action_y,
                cancel.len() as u16,
                1,
            ),
            Control::TitleKey(Key::Esc),
            cancel,
            false,
        );
        remaining
    }
}
