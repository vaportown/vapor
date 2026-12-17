// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Measure pages and hit targets from the same painted rows. Document offsets
//! stay in usize, even when a narrow window wraps one page past 65,535 lines.
use crate::{ActivePane, TuiState, ui::color};
use crossterm::event::{KeyCode as Key, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use vapor_proto::surface;

pub(crate) fn wheel(event: MouseEvent) -> Option<Key> {
    if !event.modifiers.is_empty() {
        return None;
    }
    match event.kind {
        MouseEventKind::ScrollUp => Some(Key::Up),
        MouseEventKind::ScrollDown => Some(Key::Down),
        _ => None,
    }
}

pub(crate) fn page_key(key: Key) -> bool {
    matches!(key, Key::Home | Key::End | Key::PageUp | Key::PageDown)
}

/// Enhanced keyboards distinguish hold from press. Keep navigation moving
/// without repeating a confirmation, a command or a voice shortcut.
pub(crate) fn navigable_event(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        || (key.kind == KeyEventKind::Repeat
            && key.modifiers.is_empty()
            && (page_key(key.code)
                || matches!(key.code, Key::Up | Key::Down | Key::Left | Key::Right)))
}

/// Overlap consecutive pages by one row, including in a one-line pane.
pub(crate) fn position(key: Key, current: usize, last: usize, visible: usize) -> Option<usize> {
    let step = visible.saturating_sub(1).max(1);
    let next = match key {
        Key::Home => 0,
        Key::End => last,
        Key::PageUp => current.saturating_sub(step),
        Key::PageDown => current.saturating_add(step),
        Key::Up | Key::Char('k') => current.saturating_sub(1),
        Key::Down | Key::Char('j') => current.saturating_add(1),
        _ => return None,
    };
    Some(next.min(last))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pane {
    Sessions,
    Detail,
    Pool(ActivePane),
    Missions,
    Page,
    Catalog,
    Lifecycle,
    Threads,
    Thread,
    Menu,
    Original,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Viewport {
    pub pane: Pane,
    pub area: Rect,
    pub visible: usize,
    pub first: usize,
    pub last: usize,
    thumb: Option<Rect>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Drag {
    pub pane: Pane,
    area: Rect,
    grab: u16,
}

impl Viewport {
    pub fn grab(self, x: u16, y: u16) -> Option<Drag> {
        let thumb = self.thumb?;
        if x != thumb.x || y < self.area.y || y >= self.area.bottom() {
            return None;
        }
        let grab = if y >= thumb.y && y < thumb.bottom() {
            y - thumb.y
        } else {
            thumb.height / 2
        };
        Some(Drag {
            pane: self.pane,
            area: self.area,
            grab,
        })
    }

    pub fn seek(self, drag: Drag, y: u16) -> Option<usize> {
        let thumb = self.thumb?;
        if drag.pane != self.pane || drag.area != self.area {
            return None;
        }
        if y == thumb.y + drag.grab {
            return Some(self.first);
        }
        let range = self.area.height - thumb.height;
        let line = y
            .saturating_sub(self.area.y)
            .saturating_sub(drag.grab)
            .min(range);
        Some(scale(line.into(), self.last, range.into()))
    }
}

fn scale(value: usize, max: usize, range: usize) -> usize {
    ((value as u128 * max as u128 + (range / 2) as u128) / range as u128) as usize
}

impl TuiState {
    pub(crate) fn viewport(&self, pane: Pane) -> Option<Viewport> {
        self.frame
            .borrow()
            .views
            .iter()
            .find(|view| view.pane == pane)
            .copied()
    }

    pub(crate) fn visible(&self, pane: Pane) -> usize {
        self.viewport(pane).map_or(1, |v| v.visible)
    }

    pub(crate) fn document(
        &self,
        frame: &mut Frame,
        pane: Pane,
        area: Rect,
        first: usize,
        count: usize,
    ) {
        self.track(frame, pane, area, first, count, usize::from(area.height));
    }

    /// Draw on an existing border only. Small Pool tables use every cell
    /// for data, and editors can temporarily cover a parent pane.
    pub(crate) fn track(
        &self,
        frame: &mut Frame,
        pane: Pane,
        area: Rect,
        first: usize,
        count: usize,
        visible: usize,
    ) {
        if area.is_empty() {
            return;
        }
        let last = count.saturating_sub(visible);
        let first = first.min(last);
        let mut thumb = None;
        let x = area.right();
        if last > 0
            && area.height > 1
            && x < frame.area().right()
            && frame.buffer_mut()[(x, area.y)].symbol() == "│"
        {
            let h = usize::from(area.height);
            let size = scale(visible, h, count).clamp(1, h - 1);
            let y = area.y + scale(first, h - size, last) as u16;
            let rect = Rect::new(x, y, 1, size as u16);
            for line in rect.y..rect.bottom() {
                frame.buffer_mut()[(x, line)]
                    .set_symbol("┃")
                    .set_fg(color(surface::ACCENT));
            }
            thumb = Some(rect);
            // A range is useful on a large list. Only consume unused cells
            // in its top rule, never a title, control, or document line.
            if area.y > frame.area().y && visible > 0 && area.width >= 24 {
                let label = Line::styled(
                    format!(" {}–{}/{count} ", first + 1, first + visible),
                    Style::new().fg(color(surface::MUTED)),
                );
                let width = label.width() as u16;
                let right = x - 1;
                if width + 2 < area.width
                    && (right - width..right)
                        .all(|col| frame.buffer_mut()[(col, area.y - 1)].symbol() == "─")
                {
                    frame.render_widget(label, Rect::new(right - width, area.y - 1, width, 1));
                }
            }
        }
        self.frame.borrow_mut().views.push(Viewport {
            pane,
            area,
            first,
            last,
            visible,
            thumb,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enhanced_key_repeats_move_only_unmodified_navigation_keys() {
        use crossterm::event::KeyModifiers;
        for code in [
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Char('s'),
            Key::Enter,
            Key::Char(' '),
            Key::Esc,
            Key::F(2),
        ] {
            let event = KeyEvent::new(code, KeyModifiers::NONE);
            assert!(navigable_event(event));
            assert!(!navigable_event(KeyEvent {
                kind: KeyEventKind::Release,
                ..event
            }));
            let held = KeyEvent {
                kind: KeyEventKind::Repeat,
                ..event
            };
            let navigation = !matches!(code, Key::Char(_) | Key::Enter | Key::Esc | Key::F(_));
            assert_eq!(navigable_event(held), navigation);
            assert!(!navigable_event(KeyEvent {
                modifiers: KeyModifiers::CONTROL,
                ..held
            }));
        }
    }

    #[test]
    fn page_steps_and_rail_positions_are_bounded_at_both_extremes() {
        for height in [0, 1, 9, u16::MAX as usize] {
            assert_eq!(position(Key::PageDown, usize::MAX, 123, height), Some(123));
            assert_eq!(position(Key::PageUp, 1, 1, height), Some(0));
            assert!(position(Key::PageDown, 0, 999, height).unwrap() > 0);
        }
        for count in [1, 500_000, usize::MAX] {
            assert_eq!(scale(0, count, 100), 0);
            assert_eq!(scale(100, count, 100), count);
            assert_eq!(scale(count, 100, count), 100);
        }
    }
}
