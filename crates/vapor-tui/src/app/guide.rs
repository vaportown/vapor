// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read the shortcuts that did not fit the footer. Capture only local labels
//! from the last workspace frame, never a draft, a live target or a command.

use super::{TuiState, original::Reading};
use crate::{GraphicsMode, document::Document, pointer::WidgetId, scroll::Pane, ui::color};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Paragraph},
};
use std::cell::RefCell;
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::surface;

#[derive(Clone, Debug, Default)]
pub(crate) struct Guide {
    content: Document,
    pub(super) reading: RefCell<Reading>,
}

impl TuiState {
    pub(crate) fn can_show_keys(&self) -> bool {
        self.editor == InputMode::Normal
            && !self.replying()
            && !self.reviewing_mission()
            && self.chapters.is_none()
            && self.apps.is_none()
            && self.workflows.is_none()
            && !self.editing_reader()
            && (!self.panel_focused() || self.can_show_tab_keys())
    }

    // spec[impl ui.focus.navigation]
    pub(super) fn guide_key(&mut self, key: Key, modifiers: Mods) -> bool {
        // An action can change under the guide (for example pause becomes
        // resume). Discard queued input until its target is on screen again.
        if self.returning_from_guide.get() {
            return true;
        }
        let toggle = key == Key::Char('?') && (modifiers - Mods::SHIFT).is_empty()
            || key == Key::F(1) && modifiers.is_empty();
        if let Some(guide) = &self.guide {
            if toggle || modifiers.is_empty() && matches!(key, Key::Esc | Key::Char('q')) {
                self.guide = None;
                self.returning_from_guide.set(true);
            } else {
                if modifiers.is_empty() {
                    guide.reading.borrow_mut().key(match key {
                        Key::Char('j') => Key::Down,
                        Key::Char('k') => Key::Up,
                        _ => key,
                    });
                }
                return true;
            }
        } else if toggle && self.can_show_keys() {
            self.guide = Some(Box::new(Guide::capture(self)));
        } else {
            return false;
        }
        self.frame.borrow_mut().clear();
        self.drag = None;
        self.hover = None;
        true
    }

    pub(crate) fn draw_keys_trigger(&self, frame: &mut Frame, area: Rect, used: usize) {
        if area.height < 2 || self.panel_focused() || !self.can_show_keys() {
            return;
        }
        let mut row = area;
        let mut room = usize::from(row.width).saturating_sub(used + 1);
        if room < 7 && self.workspace == WorkspaceTab::Forum && area.height >= 3 {
            // A long project title may fill the top line.
            row.y += 1;
            room = usize::from(area.width);
        }
        let label = match room {
            7.. => "? Keys",
            2.. => "?",
            _ => return,
        };
        self.guide_button(frame, row, label, WidgetId::ShowKeys);
    }

    // Share the header with the return button when the footer has no rows.
    pub(crate) fn panel_keys_trigger(&self, frame: &mut Frame, mut row: Rect) -> Rect {
        if row.width >= 16 && row.height > 0 && self.can_show_keys() {
            self.guide_button(frame, row, "? Keys", WidgetId::ShowKeys);
            row.width -= 8;
        }
        row
    }

    // spec[impl ui.action.gesture]
    fn guide_button(&self, frame: &mut Frame, row: Rect, label: &str, id: WidgetId) {
        let width = label.len() as u16;
        let hit = Rect::new(row.right() - width - 1, row.y, width, 1);
        let mut style = Style::new()
            .fg(color(surface::ACCENT))
            .bg(color(surface::PANEL));
        if self.hovered(&id) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        frame.render_widget(Line::styled(label, style), hit);
        self.record(hit, id);
    }
}

impl Guide {
    fn capture(state: &TuiState) -> Self {
        let mut guide = Self::default();
        if state.panel_focused() {
            guide.section("Shared panel");
            guide.action(if state.workspace == WorkspaceTab::Missions {
                "v return to Mission"
            } else {
                "v return to session"
            });
            guide.action("Space collapse");
            guide.action("-/= resize");
            guide.action("←/→ switch tabs");
            guide.action("[/] move tab");
            if !state.viewing_note_library() {
                guide.action("p pin or unpin");
            }
            if state.visible_rename().is_some() {
                guide.action("F2 rename tab");
            }
            guide.action("Del close tab");
            guide.action("+ choose an app");
            guide.action("+ then d for app docs");
            return guide;
        }
        guide.section(state.workspace.label());
        if state.showing_sessions() && state.can_manage_sessions() {
            guide.action(state.archive_shortcut());
        }
        let folded_link = state.temporary_reader();
        if folded_link {
            guide.action("b/v return from Links");
        }
        let current = state.frame.borrow();
        let jump = current.mission_jump().map(|jump| jump.shortcut());
        for &label in &current.shortcuts {
            match label {
                "/" | "/ search" | "g graphics" => continue,
                "r refresh" if matches!(jump, Some((Key::Char('r'), _))) => continue,
                "↑↓" => guide.action("↑↓ scroll"),
                _ if state.original.is_some() && label.starts_with("Esc ") => continue,
                _ => guide.action(label),
            }
        }
        if let Some((_, hint)) = jump {
            guide.action(hint);
        }
        if current.contains(&WidgetId::MissionKey(Key::Char('c'))) {
            guide.action("c continue chat");
            guide.action("i new chat");
        }
        if state.workspace == WorkspaceTab::Sessions {
            if state.viewing_attachment_detail() {
                guide.action("Esc back to original");
                guide.action("x collapse original");
            } else if state.original.is_some() {
                guide.action("Esc collapse original");
            } else if state.current_turn().is_some() {
                guide.action("x original turn");
            }
            if state.can_reply() {
                guide.action("i reply");
            }
            if state.rex_target().is_some() {
                guide.action("o Open in Rex");
            }
        }
        if !folded_link && state.owns_panel() {
            guide.action("v focus tabs");
            if state.can_pin_reference() {
                guide.action("+ choose an app");
            }
        }
        guide.action("/ search sessions");
        if state.workspace != WorkspaceTab::Missions {
            guide.action(state.prompt_shortcut());
        }

        guide.section("Getting around");
        guide.action("PgUp/PgDn move one page");
        guide.action("Home/End jump to an edge");
        guide.action("Wheel scroll where you point");
        guide.action("Drag the scrollbar to jump");
        guide.action("Esc go back");
        guide.action("?/F1 show or hide keys");
        guide.action("q quit from a workspace");
        if state.keep_awake.is_some() {
            guide.action("F12 keep awake");
        }

        guide.section("Workspaces");
        for tab in WorkspaceTab::ALL {
            guide.action(&format!("{} {}", tab.number_shortcut(), tab.label()));
        }
        if state.apps_directory.is_some() {
            guide.action("6 Apps");
        }
        let (mode, switch) = match state.graphics_mode {
            GraphicsMode::KittyGraphics => ("Graphics · Kitty", "g use Unicode"),
            GraphicsMode::UnicodeTruecolor => ("Graphics · Unicode", "g use Kitty graphics"),
        };
        guide.section(mode);
        guide.action(switch);
        guide.content.push(
            "\nStart in Unicode mode\nvapor tui --no-graphics",
            Style::new().fg(color(surface::MUTED)),
        );
        guide
    }

    fn section(&mut self, title: &str) {
        if !self.content.text().is_empty() {
            self.content.push("\n\n", Style::new());
        }
        self.content.push(
            title,
            Style::new()
                .fg(color(surface::PAPER))
                .add_modifier(Modifier::BOLD),
        );
    }

    fn action(&mut self, label: &str) {
        let (key, effect) = label.split_at(label.find(' ').unwrap_or(label.len()));
        self.content.push("\n", Style::new());
        self.content.push(
            key,
            Style::new()
                .fg(color(surface::ACCENT))
                .add_modifier(Modifier::BOLD),
        );
        self.content
            .push(effect, Style::new().fg(color(surface::PAPER)));
    }

    pub(crate) fn draw(&self, frame: &mut Frame, state: &TuiState) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        frame.render_widget(
            Block::default().style(Style::new().bg(color(surface::PANEL))),
            area,
        );
        let top = u16::from(area.height >= 2);
        if top > 0 {
            let title = if area.width >= 29 {
                " Keyboard and mouse"
            } else if area.width < 10 {
                ""
            } else {
                " Keys"
            };
            frame.render_widget(
                Paragraph::new(title).style(
                    Style::new()
                        .fg(color(surface::PAPER))
                        .bg(color(surface::FOOTER))
                        .add_modifier(Modifier::BOLD),
                ),
                Rect::new(area.x, area.y, area.width, 1),
            );
            if area.width >= 4 {
                let label = if area.width >= 15 { "Esc back" } else { "Esc" };
                state.guide_button(frame, area, label, WidgetId::CloseKeys);
            }
        }

        let bottom = u16::from(area.height >= 4);
        let inset = u16::from(area.width >= 8);
        let body = Rect::new(area.x, area.y + top, area.width, area.height - top - bottom);
        let panel = Block::default()
            .borders(if inset == 0 {
                Borders::NONE
            } else {
                Borders::RIGHT
            })
            .border_style(Style::new().fg(color(surface::HAIRLINE)));
        frame.render_widget(panel, body);
        let rows = Rect::new(body.x + inset, body.y, body.width - inset * 2, body.height);
        let (first, count) = self.reading.borrow_mut().draw_scrollable(
            state,
            frame,
            Pane::Guide,
            rows,
            &self.content,
        );
        if bottom > 0 {
            let end = (first + usize::from(rows.height)).min(count);
            let hint = match area.width {
                41.. => " ↑↓ scroll · PgUp/PgDn · Home/End",
                25.. => " ↑↓ · PgUp/PgDn",
                15.. => " ↑↓",
                _ => "",
            };
            let bar = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            let style = Style::new()
                .fg(color(surface::MUTED))
                .bg(color(surface::FOOTER));
            frame.render_widget(Paragraph::new(hint).style(style), bar);
            frame.render_widget(
                Line::styled(format!("{}–{end}/{count} ", first + 1), style).right_aligned(),
                bar,
            );
        }
    }
}
