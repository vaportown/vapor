// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{App, Control, Edit, Key, Reader, TuiState, clean};
use crate::ui::color;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vapor_proto::surface;

pub(in crate::app::panel) fn tail(text: &str, width: u16) -> String {
    let mut room = usize::from(width);
    let mut start = text.len();
    for (i, grapheme) in text.grapheme_indices(true).rev() {
        let Some(left) = room.checked_sub(grapheme.width()) else {
            break;
        };
        room = left;
        start = i;
    }
    clean(&text[start..], false)
}

impl Reader {
    pub(in crate::app::panel) fn draw(
        &self,
        state: &TuiState,
        frame: &mut Frame,
        mut body: Rect,
        app: App,
    ) {
        let muted = Style::new().fg(color(surface::MUTED));
        let accent = Style::new().fg(color(surface::ACCENT));
        let line = |y| Rect::new(body.x, y, body.width, 1);
        let button = |f: &mut Frame, area, key, label: &str| {
            state.panel_item(f, area, Control::ReadKey(key), label, false)
        };
        if let Some(edit) = &self.editing {
            let mut rows = Vec::new();
            let (key, label, extra) = match edit {
                Edit::Search(q) => {
                    rows.push(format!(
                        "{} › {}▏",
                        if self.filter.meaning {
                            "Meaning"
                        } else {
                            "Text"
                        },
                        tail(q, body.width.saturating_sub(11))
                    ));
                    (Key::Enter, "Enter search", " · Esc cancel")
                }
                Edit::Meeting {
                    note,
                    body: editing_text,
                    frozen,
                } => {
                    rows.push(format!(
                        "{} Title  {}",
                        if *editing_text { " " } else { "›" },
                        tail(&note.title, body.width.saturating_sub(9))
                    ));
                    rows.push(format!(
                        "{} Transcript · {} B",
                        if *editing_text { "›" } else { " " },
                        note.transcript.len()
                    ));
                    let end = note
                        .transcript
                        .floor_char_boundary(note.transcript.len().saturating_sub(180));
                    rows.push(if let Some(live) = self.mic.preview() {
                        tail(live, body.width)
                    } else if note.transcript.is_empty() {
                        "Type or paste the transcript".into()
                    } else {
                        tail(&note.transcript[end..], body.width)
                    });
                    if !*frozen && self.notice.is_none() {
                        rows.push(self.mic.status());
                    }
                    if self.mic.active() {
                        (Key::F(2), "F2 stop", " · Esc stop")
                    } else if *frozen {
                        (Key::Char('s'), "Ctrl-S retry", " · Esc cancel")
                    } else {
                        (Key::Char('s'), "Ctrl-S save", " · Tab field · Esc cancel")
                    }
                }
                Edit::Discard { draft, token } => {
                    if body.height < 3 || body.width < 25 {
                        frame.render_widget(
                            Line::styled("Esc keep · Enlarge panel", muted),
                            line(body.y),
                        );
                        return;
                    }
                    let frozen = matches!(&**draft, Edit::Meeting { frozen: true, .. });
                    rows.push(if frozen {
                        "Save unconfirmed".into()
                    } else {
                        "Unsaved meeting".into()
                    });
                    rows.push("Discard draft?".into());
                    state.frame.borrow_mut().reader_confirmation = std::sync::Arc::downgrade(token);
                    (Key::Char('d'), "Ctrl-D discard", " · Esc keep")
                }
                Edit::Confirm(url) => {
                    rows.push("Save this link?".to_string());
                    rows.push(clean(url, false));
                    (Key::Enter, "Enter save", " · Esc cancel")
                }
            };
            if self.busy {
                rows.push("Saving…".into())
            }
            if let Some(notice) = self.notice
                && !matches!(edit, Edit::Discard { .. })
            {
                rows.push(notice.into())
            }
            let count = body.height.saturating_sub(1) as usize;
            let skip = rows.len().saturating_sub(count);
            for (i, s) in rows.iter().skip(skip).enumerate() {
                frame.render_widget(
                    Line::styled(
                        s.as_str(),
                        if i + skip == 0 {
                            accent
                        } else {
                            Style::default()
                        },
                    ),
                    line(body.y + i as u16),
                );
            }
            if self.busy {
                return;
            }
            let mut action = line(body.bottom() - 1);
            action.width = action.width.min(label.width() as u16);
            button(frame, action, key, label);
            let mut rest = line(body.bottom() - 1);
            rest.x += action.width;
            rest.width -= action.width;
            let remainder = extra;
            frame.render_widget(Line::styled(remainder, muted), rest);
            if let Some((before, text)) = remainder.split_once("Esc ") {
                let gap = before.width() as u16;
                if rest.width > gap {
                    rest.x += gap;
                    rest.width -= gap;
                    button(frame, rest, Key::Esc, &format!("Esc {text}"));
                }
            }
            return;
        }
        if self.busy {
            frame.render_widget(Line::styled("Opening…", muted), body);
            return;
        }
        if let Some(p) = &self.page {
            if let Some(review) = &p.review {
                review.draw(self, p, state, frame, body);
                return;
            }
            let title = if self.all_notes() {
                Line::styled(format!("All notes · {}", p.title), accent)
            } else {
                Line::styled(p.title.as_str(), accent)
            };
            frame.render_widget(title, line(body.y));
            if body.height < 2 {
                return;
            }
            let mut back = line(body.bottom() - 1);
            back.width = back.width.min(11);
            button(frame, back, Key::Esc, "‹ Esc list");
            if p.pages > 1 && body.width >= 22 {
                let mut prev = back;
                prev.x += 11;
                prev.width = 3;
                button(frame, prev, Key::Char('<'), " < ");
                let mut next = prev;
                next.x += 3;
                button(frame, next, Key::Char('>'), " > ");
                let mut page = next;
                page.x += 3;
                page.width = body.width - 17;
                frame.render_widget(
                    Line::styled(format!("p{}/{}", p.page + 1, p.pages), muted),
                    page,
                );
            } else if body.width > 22 {
                let mut hint = back;
                hint.x += 11;
                hint.width = body.width - 11;
                frame.render_widget(Line::styled("PgUp PgDn · End", muted), hint);
            }
            body.y += 1;
            body.height -= 2;
            self.scroll.borrow_mut().draw(frame, body, &p.doc);
            return;
        }
        if let Some(notice) = self.notice {
            frame.render_widget(Line::styled(notice, muted), body);
            return;
        }
        if self.choices {
            button(
                frame,
                line(body.y),
                Key::Esc,
                "‹ Esc list · Enter review link",
            );
        } else if self.all_notes() {
            let mut heading = line(body.y);
            let label = if body.width >= 32 {
                "‹ Esc session"
            } else {
                "‹ Esc"
            };
            heading.width = heading.width.saturating_sub(label.width() as u16);
            if let Some(owner) = &state.panel.owner {
                let host = &owner.subject.host_id;
                frame.render_widget(Line::styled(format!("All notes · {host}"), accent), heading);
            }
            let mut back = line(body.y);
            back.x += heading.width;
            back.width -= heading.width;
            button(frame, back, Key::Esc, label);
        } else if app == App::Notes {
            let mut add = line(body.y);
            let label = if body.width >= 30 {
                "n Add transcript"
            } else {
                "n Add"
            };
            add.width = add.width.min(label.width() as u16 + 1);
            button(frame, add, Key::Char('n'), label);
            let mut library = line(body.y);
            library.x += add.width;
            library.width -= add.width;
            button(frame, library, Key::Char('a'), "· a All notes");
        } else {
            let mut rect = line(body.y);
            let mut remaining = body.width;
            let fmt = self.filter.format.unwrap_or("all");
            let kept = match self.filter.kept {
                None => "any",
                Some(true) => "kept",
                Some(false) => "new",
            };
            for (key, label) in [
                ('/', "/ Find".to_string()),
                ('f', format!("f {fmt}")),
                ('k', format!("k {kept}")),
                ('c', "c Choose".into()),
                (
                    'm',
                    if self.filter.meaning {
                        "m Text"
                    } else {
                        "m Meaning"
                    }
                    .into(),
                ),
            ] {
                let width = (label.len() + 1) as u16;
                if remaining < width && body.height >= 3 {
                    body.y += 1;
                    body.height -= 1;
                    rect = line(body.y);
                    remaining = body.width;
                }
                rect.width = remaining.min(width);
                button(frame, rect, Key::Char(key), &label);
                rect.x += rect.width;
                remaining -= rect.width;
            }
        }
        body.height -= 1;
        body.y += 1;
        if body.height > 1 && !self.filter.q.is_empty() && !self.choices {
            frame.render_widget(
                Line::styled(
                    format!(
                        "{} · {}",
                        if self.semantic { "Meaning" } else { "Text" },
                        self.filter.q
                    ),
                    muted,
                ),
                line(body.y),
            );
            body.height -= 1;
            body.y += 1;
        }
        if body.height > 1
            && (self.filter.offset > 0
                || self.rows.len() == if app == App::Notes { 100 } else { 25 })
            && !self.choices
        {
            body.height -= 1;
            frame.render_widget(
                Line::styled("PgUp previous · PgDn next", muted),
                line(body.bottom()),
            );
        }
        if body.is_empty() {
            return;
        }
        if self.rows.is_empty() {
            let message = if self.choices {
                "No links awaiting a choice"
            } else if self.all_notes() {
                if self.filter.offset == 0 {
                    "No notes on this host"
                } else {
                    "No more notes · PgUp back"
                }
            } else if app == App::Notes {
                "No notes in this session"
            } else {
                "No matching links"
            };
            frame.render_widget(Line::styled(message, muted), body);
            return;
        }
        let show_excerpt = body.height > 1
            && self
                .rows
                .get(self.selected)
                .is_some_and(|r| !r.info.is_empty());
        let count = usize::from(body.height) - usize::from(show_excerpt);
        let start = (self.selected + 1).saturating_sub(count);
        for (i, row) in self.rows.iter().enumerate().skip(start).take(count) {
            let rect = line(body.y);
            state.panel_item(
                frame,
                rect,
                Control::ReadRow(i),
                &row.title,
                i == self.selected,
            );
            body.y += 1;
            if i == self.selected && show_excerpt {
                frame.render_widget(Line::styled(row.info.as_str(), muted), line(body.y));
                body.y += 1;
            }
        }
    }
}
