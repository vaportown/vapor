// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pointer actions use the same key path, bound to the pin or preview that
//! supplied the visible label. A repaint cannot retarget a buffered click.
use super::{Frame, Key, Page, Query, Rect, Stamp, TuiState, Visit};
use crate::{pointer::WidgetId, ui};
use ratatui::{
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};
use vapor_proto::surface;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Expand(Box<Query>),
    Preview(Key, Option<Stamp>),
}

impl TuiState {
    pub(in crate::app::panel) fn browser_trigger(&self, frame: &mut Frame, body: Rect) {
        let label = super::super::EXPAND;
        if body.is_empty() || usize::from(body.width) < label.len() {
            return;
        }
        let Some(pin) = self.inspect_browser() else {
            return;
        };
        let target = WidgetId::Browser(Target::Expand(Box::new(pin)));
        let area = Rect::new(body.x, body.y, label.len() as u16, 1);
        let mut style = Style::new()
            .fg(ui::color(surface::ACCENT))
            .add_modifier(Modifier::BOLD);
        if self.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        self.record(area, target);
        frame.render_widget(Line::styled(label, style), area);
    }

    pub(crate) fn browser_click(&mut self, target: &Target) {
        match target {
            Target::Expand(pin)
                if !self.browser_expanded()
                    && !self.replying()
                    && self.inspect_browser().as_ref() == Some(pin.as_ref()) =>
            {
                self.panel.focused = true;
                self.browser_key(Key::Char('e'));
            }
            Target::Preview(key, stamp)
                if self.browser_expanded()
                    && self
                        .panel
                        .browser
                        .0
                        .as_ref()
                        .is_some_and(|v| v.checked == *stamp) =>
            {
                self.browser_key(*key);
            }
            _ => {}
        }
    }
}

impl Visit {
    pub(super) fn draw_keys(
        &self,
        state: &TuiState,
        frame: &mut Frame,
        page: Option<&Page>,
    ) -> u16 {
        let area = frame.area();
        let mut keys = vec![("Esc back", Key::Esc)];
        if let Some(page) = page {
            keys.push(("r refresh", Key::Char('r')));
            if self.image.is_some() {
                keys.push((if self.zoom { "z fit" } else { "z zoom" }, Key::Char('z')));
                if self.zoom {
                    keys.extend([
                        ("← left", Key::Left),
                        ("→ right", Key::Right),
                        ("↑ up", Key::Up),
                        ("↓ down", Key::Down),
                    ]);
                }
            }
            keys.push(("o open in Browser", Key::Char('o')));
            if page.can_pick {
                keys.push(("c choose element", Key::Char('c')));
            }
        }
        let labels = keys.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        let mut places = Vec::new();
        let rows = ui::shortcut_rows_with_targets(
            area.width,
            (area.height / 3).clamp(1, 6),
            &labels,
            |i, rect| places.push((keys[i].1, rect)),
        );
        let height = rows.len() as u16;
        let y = area.bottom() - height;
        for (key, mut rect) in places {
            rect.x += area.x;
            rect.y += y;
            state.record(rect, WidgetId::Browser(Target::Preview(key, self.checked)));
        }
        frame.render_widget(
            Paragraph::new(rows),
            Rect::new(area.x, y, area.width, height),
        );
        height
    }
}
