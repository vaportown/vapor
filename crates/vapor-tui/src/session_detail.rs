// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A terminal detail keeps the latest turn in view and exposes the complete text on demand.

use crate::{TuiState, pointer::WidgetId, ui::color, wrapped::Wrapped};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span, Text},
};
use std::cell::Cell;
use vapor_app_core::InputMode;
use vapor_proto::surface;

// Host failures can publish a local excerpt through the digest channel.
// Reserve the summary marker for generated text, including a prior chapter.
pub(crate) fn generated(text: &str) -> bool {
    !text.starts_with("Excerpt · ")
        && !text.starts_with("Summary unavailable.")
        && text != "The first turn has no generated summary."
}

/// Both borders, the current activity, the chapter and the latest turn.
pub(crate) const SUMMARY_ROWS: u16 = 5;

pub(crate) struct Sections {
    pub pending: bool,
    pub same_digest: bool,
    pub confirmed: Option<[Line<'static>; 2]>,
    pub chapter: (&'static str, Line<'static>),
    pub latest: (&'static str, Line<'static>),
}

#[derive(Clone, Copy, Debug, Default)]
struct Position {
    pending: Option<bool>,
    offset: usize,
    last: usize,
    first_step: usize,
    step: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Reader(Cell<Position>);

impl Reader {
    pub(crate) fn offset(&self) -> usize {
        self.0.get().offset
    }

    pub(crate) fn clear(&self) {
        self.0.set(Position::default());
    }

    pub(crate) fn scrolled(&self) -> bool {
        self.0.get().offset > 0
    }

    pub(crate) fn key(&self, key: KeyCode) -> bool {
        let mut page = self.0.get();
        if page.last == 0 {
            return false;
        }
        page.offset = match key {
            KeyCode::Esc if page.offset > 0 => 0,
            KeyCode::Home => 0,
            KeyCode::End => page.last,
            // The opening preview can skip over a saved chapter. Visit
            // the first full page before returning to that preview.
            KeyCode::PageUp if page.offset > page.first_step && page.offset <= page.step => {
                page.first_step
            }
            KeyCode::PageUp => page.offset.saturating_sub(page.step),
            KeyCode::PageDown if page.offset == 0 => page.first_step.min(page.last),
            KeyCode::PageDown => page.offset.saturating_add(page.step).min(page.last),
            _ => return false,
        };
        self.0.set(page);
        true
    }

    pub(crate) fn wheel(&self, delta: i16) {
        let mut page = self.0.get();
        page.offset = page
            .offset
            .saturating_add_signed(isize::from(delta))
            .min(page.last);
        self.0.set(page);
    }

    pub(crate) fn seek(&self, offset: usize) {
        let mut page = self.0.get();
        page.offset = offset.min(page.last);
        self.0.set(page);
    }
}

struct Part<'a> {
    paragraph: Wrapped<'a>,
    rows: usize,
    preview: usize,
    turn_label_x: Option<u16>,
}

impl<'a> Part<'a> {
    fn new(paragraph: Wrapped<'a>) -> Self {
        let rows = paragraph.rows;
        Self {
            paragraph,
            rows,
            preview: rows,
            turn_label_x: None,
        }
    }
}

// Preserve a line of each text in the initial view. On short terminals keep
// the summary marker inline if it fits without wrapping the text.
fn pair(
    lines: [(&'static str, Line<'static>); 2],
    width: u16,
    space: usize,
    same_digest: bool,
) -> [Part<'static>; 2] {
    if same_digest {
        // The two labels have separate actions even when they share a line.
        // On very narrow terminals move the turn label beside its text.
        let [(_, line), (turn, _)] = lines;
        let prefix = if line.spans.first().is_some_and(|s| generated(&s.content)) {
            "✦ "
        } else {
            ""
        };
        let turn = turn.trim_start_matches("✦ ");
        let style = Style::new().fg(color(surface::MUTED));
        let mut title = Line::styled(format!("{prefix}Chapter"), style);
        let mut text = Text::default();
        let mut turn_label_x = None;
        if title.width() + 3 + turn.len() <= usize::from(width) {
            title.push_span(Span::styled(" · ", style));
            turn_label_x = Some(title.width() as u16);
            title.push_span(Span::styled(turn, style));
        } else if space == 0 || space >= 3 {
            text.push_line(Line::styled(turn, style));
        }
        text.push_line(line);
        let mut chapter = Part::new(Wrapped::new(Text::from(title), width));
        chapter.turn_label_x = turn_label_x;
        let mut latest = Part::new(Wrapped::new(text, width));
        chapter.preview = chapter.rows.min(space.saturating_sub(1));
        latest.preview = latest.rows.min(space - chapter.preview);
        return [chapter, latest];
    }
    let [mut first, mut second] = lines.map(|(label, mut line)| {
        let label = if line.spans.first().is_some_and(|s| !generated(&s.content)) {
            label.strip_prefix("✦ ").unwrap_or(label)
        } else {
            label
        };
        let mut text = Text::default();
        if space >= 6 {
            text.push_line("");
        }
        if space == 0 || space >= 4 {
            text.push_line(Line::styled(label, Style::new().fg(color(surface::MUTED))));
        } else if label.starts_with("✦ ") && line.width() + 2 <= usize::from(width) {
            line.spans.insert(
                0,
                Span::styled("✦ ", Style::new().fg(color(surface::MUTED))),
            );
        }
        text.push_line(line);
        Part::new(Wrapped::new(text, width))
    });
    let split = (space / 2).max(space.saturating_sub(second.rows));
    first.preview = first.rows.min(split);
    second.preview = second.rows.min(space - first.preview);
    [first, second]
}

fn parts(body: Wrapped<'_>, sections: Option<Sections>, area: Rect) -> Vec<Part<'_>> {
    let mut header = Part::new(body);
    let Some(sections) = sections else {
        return vec![header];
    };
    header.preview = header
        .rows
        .min(usize::from(area.height.saturating_sub(4).max(1)));
    let mut space = usize::from(area.height) - header.preview;
    let mut parts = vec![header];
    if let Some([chapter, latest]) = sections.confirmed {
        // A short detail opens on the original. The confirmed pair remains
        // between the header and the request when the reader pages through it.
        let prior = if space >= 8 { space / 2 } else { 0 };
        for part in pair(
            [("✦ Chapter", chapter), ("✦ Latest turn", latest)],
            area.width,
            prior,
            sections.same_digest,
        ) {
            space -= part.preview;
            parts.push(part);
        }
    }
    for part in pair(
        [sections.chapter, sections.latest],
        area.width,
        space,
        !sections.pending && sections.same_digest,
    ) {
        space -= part.preview;
        parts.push(part);
    }
    for part in &mut parts {
        if space > 0 && part.preview > 0 {
            let spare = space.min(part.rows - part.preview);
            part.preview += spare;
            space -= spare;
        }
    }
    parts
}

// spec[impl ui.navigation.compact-detail]
pub(crate) fn draw(
    frame: &mut Frame,
    state: &TuiState,
    area: Rect,
    border_y: u16,
    body: Wrapped<'_>,
    sections: Option<Sections>,
) {
    if area.is_empty() {
        state.detail_reader.clear();
        return;
    }

    let pending = sections.as_ref().map(|s| s.pending);
    let parts = parts(body, sections, area);
    let total = parts
        .iter()
        .fold(0_usize, |rows, part| rows.saturating_add(part.rows));
    let last = total.saturating_sub(usize::from(area.height));
    let old = state.detail_reader.0.get();
    let offset = if old.pending == pending {
        if old.offset > 0 && old.offset == old.last {
            last
        } else {
            old.offset.min(last)
        }
    } else {
        0
    };

    // The opening view previews several regions of one document. Begin the
    // next page one row before the first gap, so paging cannot skip text.
    let step = usize::from(area.height.saturating_sub(1).max(1));
    let mut contiguous = 0_usize;
    for part in &parts {
        contiguous = contiguous.saturating_add(part.preview);
        if part.preview < part.rows {
            break;
        }
    }
    state.detail_reader.0.set(Position {
        pending,
        offset,
        last,
        first_step: step.min(contiguous.saturating_sub(1).max(1)),
        step,
    });
    if state.editor == InputMode::Normal {
        state.document(frame, crate::scroll::Pane::Detail, area, offset, total);
        state.record(area, WidgetId::DetailBody);
    }
    let count = parts.len();
    let mut skip = offset;
    let mut y = area.y;
    for (idx, part) in parts.into_iter().enumerate() {
        if skip >= part.rows {
            skip -= part.rows;
            continue;
        }
        let available = if offset == 0 && last > 0 {
            part.preview
        } else {
            part.rows - skip
        };
        let visible = available.min(usize::from(area.bottom() - y)) as u16;
        if visible > 0 {
            let rect = Rect::new(area.x, y, area.width, visible);
            part.paragraph.draw(frame, rect, skip);
            if idx != 0 && state.detail_buttons() {
                if idx + 1 == count && state.current_turn().is_some() {
                    state.record(rect, WidgetId::DetailPage(KeyCode::Char('x')));
                } else if idx == 1 && (count == 5 || pending == Some(false)) {
                    let mut chapter = rect;
                    if let Some(x) = part.turn_label_x {
                        chapter.width = x;
                        // An older confirmed turn must not open the pending reply.
                        if pending == Some(false) && state.current_turn().is_some() {
                            let turn = Rect::new(rect.x + x, y, rect.width - x, 1);
                            state.record(turn, WidgetId::DetailPage(KeyCode::Char('x')));
                        }
                    }
                    if state.may_read_chapters() {
                        state.record(chapter, WidgetId::Chapter);
                    }
                }
            }
            y += visible;
        }
        skip = 0;
    }
    if last == 0 || !state.detail_buttons() {
        return;
    }
    let mut x = area.x;
    for (enabled, key, shortcut, button) in [
        (offset > 0, KeyCode::PageUp, "PgUp previous", "Previous"),
        (offset < last, KeyCode::PageDown, "PgDn more", "More"),
    ] {
        let hint = if state.detail_shortcuts() {
            shortcut
        } else {
            button
        };
        if !enabled || x.saturating_add(hint.len() as u16) > area.right() {
            continue;
        }
        let target = WidgetId::DetailPage(key);
        let rect = Rect::new(x, border_y, hint.len() as u16, 1);
        let mut style = Style::new().fg(color(surface::ACCENT));
        if state.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        state.record(rect, target);
        frame.render_widget(Line::styled(hint, style), rect);
        x = rect.right().saturating_add(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphicsMode;
    use ratatui::{Terminal, backend::TestBackend};

    fn render(state: &TuiState, width: u16, pending: bool) -> String {
        render_at(state, width, 15, pending, None)
    }

    fn render_at(
        state: &TuiState,
        width: u16,
        rows: u16,
        pending: bool,
        confirmed: Option<[Line<'static>; 2]>,
    ) -> String {
        let chapter = if pending {
            format!("Request start {}request-tail", "source line ".repeat(70))
        } else {
            "The chapter is ready".into()
        };
        let latest = if pending {
            format!("Response start {}response-tail", "another line ".repeat(70))
        } else {
            "The result is ready".into()
        };
        let detail = Sections {
            pending,
            same_digest: false,
            confirmed,
            chapter: ("Chapter", Line::from(chapter)),
            latest: ("Latest turn", Line::from(latest)),
        };
        render_sections(state, width, rows, detail)
    }

    fn render_sections(state: &TuiState, width: u16, rows: u16, detail: Sections) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, rows + 1)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    state,
                    Rect::new(1, 0, width - 2, rows),
                    rows,
                    Wrapped::new(Text::from("Original title\nReading files"), width - 2),
                    Some(detail),
                );
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    // spec[verify ui.navigation.compact-detail]
    #[test]
    fn paging_back_from_the_end_reaches_the_rows_hidden_by_a_preview() {
        for width in [30, 54] {
            let mut state =
                TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
            state.set_terminal_width(width);
            state.handle_key(KeyCode::Char('1'));
            let page = |state: &TuiState| {
                render_sections(
                    state,
                    width,
                    6,
                    Sections {
                        pending: true,
                        same_digest: false,
                        confirmed: Some([Line::from("Saved chapter"), Line::from("Saved reply")]),
                        chapter: ("Chapter", Line::from("Latest question")),
                        latest: ("Latest turn", Line::from("Latest answer")),
                    },
                )
            };
            let opening = page(&state);
            assert!(opening.contains("Latest answer") && !opening.contains("Saved chapter"));
            state.handle_key(KeyCode::End);
            let end = page(&state);
            assert!(
                end.contains("Saved reply") && !end.contains("Saved chapter"),
                "{end}"
            );
            state.handle_key(KeyCode::PageUp);
            let previous = page(&state);
            assert!(previous.contains("Saved chapter"), "{previous}");
            state.handle_key(KeyCode::PageUp);
            assert_eq!(page(&state), opening);
        }
    }

    // spec[verify ui.navigation.compact-detail]
    #[test]
    fn a_pending_original_keeps_the_confirmed_pair_in_the_scrollable_detail() {
        for width in [30, 54] {
            let mut state =
                TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
            state.set_terminal_width(width);
            state.handle_key(KeyCode::Char('1'));
            let view = |state: &TuiState, height| {
                let confirmed = [
                    Line::from(format!(
                        "Saved chapter {}chapter-tail",
                        "detail ".repeat(55)
                    )),
                    Line::from(format!("Saved turn {}turn-tail", "detail ".repeat(48))),
                ];
                render_at(state, width, height, true, Some(confirmed))
            };
            let first = view(&state, 15);
            let labels = [
                "Saved chapter",
                "Saved turn",
                "Request start",
                "Response start",
            ];
            let positions = labels.map(|label| {
                first
                    .find(label)
                    .unwrap_or_else(|| panic!("{label}: {first}"))
            });
            assert!(positions.windows(2).all(|p| p[0] < p[1]), "{first}");

            let compact = view(&state, 6);
            assert!(
                compact.contains("Request start") && compact.contains("Response start"),
                "{compact}"
            );
            let mut seen = String::new();
            for _ in 0..40 {
                state.handle_key(KeyCode::PageDown);
                seen.push_str(&view(&state, 6));
            }
            for marker in ["chapter-tail", "turn-tail", "request-tail", "response-tail"] {
                assert!(seen.contains(marker), "Missing {marker} at width {width}");
            }
            state.handle_key(KeyCode::Esc);
            assert_eq!(first, view(&state, 15));
        }
    }

    // spec[verify ui.navigation.compact-detail]
    #[test]
    fn pending_text_and_its_replacement_are_readable_at_both_compact_widths() {
        for width in [30, 54] {
            let mut state =
                TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
            state.set_terminal_width(width);
            state.handle_key(KeyCode::Char('1'));
            let first = render(&state, width, true);
            assert!(
                first.contains("Request start") && first.contains("Response start"),
                "{first}"
            );
            assert!(first.contains("PgDn more"));
            let mut saw_request = false;
            let mut saw_response = false;
            for _ in 0..20 {
                state.handle_key(KeyCode::PageDown);
                let view = render(&state, width, true);
                saw_request |= view.contains("request-tail");
                saw_response |= view.contains("response-tail");
            }
            assert!(saw_request && saw_response);
            state.handle_key(KeyCode::Home);
            assert_eq!(render(&state, width, true), first);
            state.handle_key(KeyCode::End);
            assert!(render(&state, width, true).contains("response-tail"));
            let finished = render(&state, width, false);
            assert!(finished.contains("Original title"));
            assert!(finished.contains("The chapter is ready"));
            assert!(finished.find("The chapter is ready") < finished.find("The result is ready"));
            assert!(finished.contains("The result is ready"));
            assert!(!finished.contains("response-tail") && !finished.contains("PgUp"));
        }
    }
}
