// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{App, Control, Document, Edit, Key, Reader, Reading, Tail, TuiState, clean};
use crate::{document::source_text, ui::color};
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};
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

/// Render only a bounded tail while writing. Index the full draft on demand
/// and keep scrolling separate from the insertion point and save payload.
#[derive(Clone, Default)]
pub(super) struct DraftView {
    rect: Cell<Rect>,
    reading: RefCell<Reading>,
    doc: Option<Arc<Document>>,
}

impl DraftView {
    fn literal(text: &str) -> Document {
        let mut doc = Document::default();
        doc.push(&source_text(text), Style::default());
        doc
    }

    fn draw(&self, frame: &mut Frame, area: Rect, text: &str, follow: bool) {
        self.rect.set(area);
        if let Some(doc) = &self.doc {
            self.reading.borrow_mut().draw(frame, area, doc);
            return;
        }
        // Keep short dictation segments together in a collapsed, one-row preview.
        if follow && area.height == 1 && text.len() <= usize::from(area.width) * 4 {
            let one = clean(text, false);
            if one.width() <= usize::from(area.width) {
                frame.render_widget(Line::raw(one), area);
                return;
            }
        }
        let mut reading = Reading::default();
        let mut source = text;
        if follow {
            reading.start_at_end();
            let bytes = usize::from(area.width) * usize::from(area.height) * 4;
            let start = text.floor_char_boundary(text.len().saturating_sub(bytes));
            source = &text[start..];
        }
        reading.draw(frame, area, &Self::literal(source));
    }
}

impl Reader {
    pub(super) fn scroll_preview(&mut self, key: Key) -> bool {
        if !matches!(
            key,
            Key::Home | Key::End | Key::PageUp | Key::PageDown | Key::Up | Key::Down
        ) {
            return false;
        }
        let (text, follow) = match self.editing.as_ref() {
            Some(Edit::Meeting { note, .. }) => (&note.transcript, true),
            Some(Edit::Confirm { url, .. }) => (url, false),
            _ => return false,
        };
        let view = &mut self.preview;
        if view.rect.get().is_empty() {
            return true;
        }
        let reading = view.reading.get_mut();
        if view.doc.is_none() {
            let doc = DraftView::literal(text);
            if follow {
                reading.start_at_end();
            }
            reading.layout(view.rect.get(), &doc);
            view.doc = Some(Arc::new(doc));
        }
        reading.key(key)
    }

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
            let mut preview = None;
            let mut meeting_button = None;
            let (key, label, extra) = match edit {
                Edit::Article(draft) => {
                    return draft.draw(state, frame, body, self.busy, self.notice);
                }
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
                Edit::Meeting { .. } if self.mic.confirmation.is_some() => {
                    if body.height < 3 || body.width < 26 {
                        frame.render_widget(
                            Line::styled("Esc cancel · Enlarge panel", muted),
                            line(body.y),
                        );
                        return;
                    }
                    if let Some(token) = &self.mic.confirmation {
                        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(token);
                    }
                    rows.push("Start meeting on this Mac?".into());
                    rows.push("Up to 4 hours · F3 finish".into());
                    if body.height >= 4 {
                        rows.push("Review before saving".into());
                    }
                    (Key::Enter, "Enter start", " · Esc cancel")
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
                    let prefix = if *editing_text { "›" } else { " " };
                    let field = if note.personal {
                        "Personal note"
                    } else {
                        "Transcript"
                    };
                    let mut summary = format!("{prefix} {field} · {} B", note.transcript.len());
                    if !note.personal && !*frozen && !self.mic.active() && self.notice.is_none() {
                        let label = "F3 meeting";
                        if summary.width() + 3 + label.width() > usize::from(body.width) {
                            summary = format!("{prefix} {field}");
                        }
                        summary.push_str(" · ");
                        if summary.width() + label.width() <= usize::from(body.width) {
                            meeting_button = Some((rows.len(), summary.width() as u16, label));
                            summary.push_str(label);
                        }
                    }
                    rows.push(summary);
                    rows.push(if let Some(live) = self.mic.preview() {
                        tail(live, body.width)
                    } else if note.transcript.is_empty() {
                        if note.personal {
                            "Write a private note"
                        } else {
                            "Type or paste the transcript"
                        }
                        .into()
                    } else {
                        preview = Some((rows.len(), note.transcript.as_str(), true));
                        String::new()
                    });
                    if self.mic.active() {
                        rows.push(self.mic.status());
                    } else if !*frozen && self.notice.is_none() && body.height >= 5 {
                        if note.personal {
                            rows.push("Only you can read this note".into());
                        } else {
                            rows.push(self.mic.status());
                        }
                    }
                    if self.mic.long() {
                        (Key::F(3), "F3 finish", " · Esc keep")
                    } else if self.mic.active() {
                        (Key::F(2), "F2 stop", " · Esc stop")
                    } else if *frozen {
                        (Key::Char('s'), "Ctrl-S retry", " · Esc cancel")
                    } else {
                        (Key::Char('s'), "Ctrl-S save", " · Esc cancel")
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
                        if matches!(&**draft,Edit::Meeting {note,..} if note.personal) {
                            "Unsaved note"
                        } else {
                            "Unsaved meeting"
                        }
                        .into()
                    });
                    rows.push("Discard draft?".into());
                    state.frame.borrow_mut().reader_confirmation = std::sync::Arc::downgrade(token);
                    (Key::Char('d'), "Ctrl-D discard", " · Esc keep")
                }
                Edit::Confirm {
                    url,
                    token,
                    private,
                } => {
                    // Give the prompt, scrollable URL and action one row
                    // each before enabling Enter for this exact selection.
                    if body.height < 3 + u16::from(self.notice.is_some()) || body.width < 23 {
                        frame.render_widget(
                            Line::styled("Esc cancel · Enlarge panel", muted),
                            line(body.y),
                        );
                        return;
                    }
                    if !self.busy {
                        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(token);
                    }
                    rows.push(
                        if *private {
                            "Save privately?"
                        } else {
                            "Save this link?"
                        }
                        .to_string(),
                    );
                    preview = Some((rows.len(), url.as_str(), false));
                    rows.push(String::new());
                    (Key::Enter, "Enter save", " · Esc cancel")
                }
                Edit::Saving { before, token } => {
                    if body.height < 4 || body.width < 28 {
                        frame.render_widget(
                            Line::styled("Esc cancel · Enlarge panel", muted),
                            line(body.y),
                        );
                        return;
                    }
                    if !self.busy {
                        state.frame.borrow_mut().reader_confirmation = Arc::downgrade(token);
                    }
                    rows.push(
                        if before.enabled {
                            "Auto-save on"
                        } else {
                            "Auto-save off"
                        }
                        .into(),
                    );
                    rows.push(
                        if before.replies_only {
                            "Sent replies only"
                        } else {
                            "Prompts, replies, your notes"
                        }
                        .into(),
                    );
                    rows.push("This host · no transcripts".into());
                    (
                        Key::Enter,
                        if before.enabled {
                            "Enter Turn off"
                        } else {
                            "Enter Turn on"
                        },
                        " · Esc cancel",
                    )
                }
            };
            if self.busy {
                rows.push("Saving…".into())
            }
            if let Some(notice) = self.notice
                && !matches!(edit, Edit::Discard { .. })
            {
                if let Some(offset) = notice.find("F3 ")
                    && notice.width() <= usize::from(body.width)
                    && matches!(edit, Edit::Meeting { frozen: false, note, .. } if !note.personal)
                {
                    let (prefix, label) = notice.split_at(offset);
                    meeting_button = Some((rows.len(), prefix.width() as u16, label));
                }
                rows.push(notice.into())
            }
            if body.height == 1 && self.mic.long() {
                let status = self.mic.status();
                let short = status
                    .split_once(" · ")
                    .map_or(status.as_str(), |(_, time)| time);
                button(frame, body, Key::F(3), &format!("F3 finish · {short}"));
                return;
            }
            let count = body.height.saturating_sub(1) as usize;
            let skip = rows.len().saturating_sub(count);
            let spare = count.saturating_sub(rows.len()) as u16;
            let mut next = body.y;
            for (i, s) in rows.iter().skip(skip).enumerate() {
                if let Some((index, text, follow)) = preview
                    && index == i + skip
                {
                    let area = Rect {
                        height: spare + 1,
                        ..line(next)
                    };
                    self.preview.draw(frame, area, text, follow);
                    next = area.bottom();
                    continue;
                }
                frame.render_widget(
                    Line::styled(
                        s.as_str(),
                        if i + skip == 0 {
                            accent
                        } else {
                            Style::default()
                        },
                    ),
                    line(next),
                );
                if let Some((index, offset, label)) = meeting_button
                    && index == i + skip
                {
                    button(
                        frame,
                        Rect::new(body.x + offset, next, label.width() as u16, 1),
                        Key::F(3),
                        label,
                    );
                }
                next += 1;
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
        let (rows, selected) = if let Tail::Checking(rows) = &self.tail {
            (rows, rows.len() - 1)
        } else if self.busy {
            frame.render_widget(Line::styled("Opening…", muted), body);
            return;
        } else {
            (&self.rows, self.selected)
        };
        if let Some(p) = &self.page {
            if let Some(details) = &p.note
                && details.draw(state, frame, body)
            {
                return;
            }
            if let Some(review) = &p.review {
                review.draw(self, p, state, frame, body);
                return;
            }
            let title = if let Some(details) = &p.note {
                let mut text = if self.all_notes() {
                    format!("All notes · {}", p.title)
                } else {
                    p.title.clone()
                };
                if text.width() + 3 + details.summary.width() <= usize::from(body.width) {
                    text.push_str(" · ");
                    text.push_str(&details.summary);
                }
                Line::styled(text, accent)
            } else {
                Line::styled(p.title.as_str(), accent)
            };
            frame.render_widget(title, line(body.y));
            if body.height < 2 {
                return;
            }
            let counter = format!("p{}/{}", p.page + 1, p.pages);
            let edit = p.source.as_ref().filter(|_| {
                body.height >= 3
                    && body.width >= 24
                    && (p.pages <= 1 || usize::from(body.width) >= 20 + counter.len())
            });
            let mut back = line(body.bottom() - 1);
            back.width = back.width.min(if edit.is_some() { 9 } else { 11 });
            button(
                frame,
                back,
                Key::Esc,
                state.panel_hint(
                    if edit.is_some() {
                        "Esc list"
                    } else {
                        "‹ Esc list"
                    },
                    "‹ List",
                ),
            );
            if let Some(details) = &p.note {
                details.button(
                    state,
                    frame,
                    Rect::new(back.right(), back.y, body.width - back.width, 1),
                );
            } else if p.pages > 1 && body.width >= 22 {
                let mut prev = back;
                prev.x = back.right();
                prev.width = if edit.is_some() { 2 } else { 3 };
                button(frame, prev, Key::Char('<'), "<");
                let mut next = prev;
                next.x = prev.right();
                button(frame, next, Key::Char('>'), ">");
                let mut page = next;
                page.x = next.right();
                page.width = body.right() - page.x;
                frame.render_widget(Line::styled(counter, muted), page);
            } else if body.width > 22
                && state.panel_shortcuts()
                && (edit.is_none() || body.width >= 33)
            {
                let mut hint = back;
                hint.x += 11;
                hint.width = body.width - 11;
                frame.render_widget(Line::styled("PgUp PgDn · End", muted), hint);
            }
            if let Some(source) = edit {
                source.button(state, frame, Rect::new(body.right() - 6, back.y, 6, 1));
            }
            body.y += 1;
            body.height -= 2;
            self.scroll.borrow_mut().draw(frame, body, &p.doc);
            return;
        }
        if let Some(notice) = self.notice {
            let status = match notice.split_once(" · ") {
                Some((status, keys))
                    if keys.starts_with("Esc ")
                        || keys.starts_with("r ")
                        || keys.starts_with("Enter ") =>
                {
                    status
                }
                _ => notice,
            };
            if app == App::Notes && self.retry.is_some() && body.height > 1 {
                frame.render_widget(Line::styled(status, muted), line(body.y));
                let mut retry = line(body.y + 1);
                retry.width = retry.width.min(7);
                button(
                    frame,
                    retry,
                    Key::Char('r'),
                    state.panel_hint("r retry", "Retry"),
                );
                let back = if matches!(self.scope, super::NotesScope::Library) {
                    state.panel_hint("Esc session", "Session")
                } else {
                    state.panel_hint("Esc list", "List")
                };
                button(
                    frame,
                    Rect::new(
                        retry.right() + 2,
                        retry.y,
                        body.width.saturating_sub(9).min(back.width() as u16),
                        1,
                    ),
                    Key::Esc,
                    back,
                );
                return;
            }
            frame.render_widget(Line::styled(state.panel_hint(notice, status), muted), body);
            if matches!(self.retry, Some(super::Action::Saving(None))) && body.height > 1 {
                let mut check = line(body.y + 1);
                check.width = check.width.min(8);
                button(
                    frame,
                    check,
                    Key::Char('r'),
                    state.panel_hint("r check", "Check"),
                );
                let mut back = line(body.y + 1);
                back.x += check.width;
                back.width -= check.width;
                button(frame, back, Key::Esc, state.panel_hint("Esc list", "List"));
            }
            return;
        }
        if self.choices {
            button(
                frame,
                line(body.y),
                Key::Esc,
                state.panel_hint("‹ Esc list · Enter review link", "‹ List"),
            );
        } else if self.all_notes() {
            let mut heading = line(body.y);
            let label = if body.width >= 32 {
                state.panel_hint("‹ Esc session", "‹ Session")
            } else {
                state.panel_hint("‹ Esc", "‹ Back")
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
            let (shortcut, action) = if body.width >= 36 {
                ("n Add transcript", "Add transcript")
            } else {
                ("n Meeting", "Meeting")
            };
            let label = state.panel_hint(shortcut, action);
            // Keep the hit area and gap between Meeting and Note when
            // focus moves to the session and their shortcut labels disappear.
            add.width = add.width.min(shortcut.width() as u16 + 1);
            button(frame, add, Key::Char('n'), label);
            let mut library = line(body.y);
            library.x += add.width;
            library.width -= add.width;
            let mut write = library;
            write.width = write.width.min(8);
            button(
                frame,
                write,
                Key::Char('w'),
                state.panel_hint("w Note", "Note"),
            );
            library.x += write.width;
            library.width -= write.width;
            button(
                frame,
                library,
                Key::Char('a'),
                if body.width >= 29 {
                    state.panel_hint("a All notes", "All notes")
                } else {
                    state.panel_hint("a All", "All")
                },
            );
        } else {
            let mut rect = line(body.y);
            let mut remaining = body.width;
            let fmt = self.filter.format.unwrap_or("all");
            let kept = match self.filter.kept {
                None => "any",
                Some(true) => "kept",
                Some(false) => "new",
            };
            for (key, action) in [
                ('/', "Find"),
                ('f', fmt),
                ('k', kept),
                ('c', "Choose"),
                (
                    'm',
                    if self.filter.meaning {
                        "Text"
                    } else {
                        "Meaning"
                    },
                ),
                ('a', "Auto-save"),
            ] {
                // Reserve the shortcut cells in both states to avoid reflow on focus.
                let width = (action.len() + 3) as u16;
                if remaining < width && body.height >= 3 {
                    body.y += 1;
                    body.height -= 1;
                    rect = line(body.y);
                    remaining = body.width;
                }
                rect.width = remaining.min(width);
                button(
                    frame,
                    rect,
                    Key::Char(key),
                    state.panel_hint(&format!("{key} {action}"), action),
                );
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
        let footer = body.height > 1
            && !self.choices
            && !rows.is_empty()
            && (self.filter.offset > 0 || self.more(app) || matches!(self.tail, Tail::End));
        if footer {
            body.height -= 1;
        }
        if body.is_empty() {
            return;
        }
        if rows.is_empty() {
            let message = if self.choices {
                "No links awaiting a choice"
            } else if self.filter.offset > 0 {
                state.panel_hint("No more results · PgUp back", "No more results")
            } else if self.all_notes() {
                "No notes on this host"
            } else if app == App::Notes {
                "No notes in this session"
            } else {
                "No matching links"
            };
            frame.render_widget(Line::styled(message, muted), body);
            return;
        }
        let show_excerpt =
            body.height > 1 && rows.get(selected).is_some_and(|r| !r.info.is_empty());
        let count = usize::from(body.height) - usize::from(show_excerpt);
        let start = self.list.reveal(selected, rows.len(), count);
        if footer {
            let hint = if self.busy {
                "Loading more…"
            } else if !self.more(app) && start + count >= rows.len() {
                state.panel_hint("End of list · PgUp back", "End of list")
            } else if start == 0 && self.filter.offset == 0 {
                state.panel_hint("PgDn scroll", "More results")
            } else {
                state.panel_hint("PgUp · PgDn scroll", "More results")
            };
            frame.render_widget(Line::styled(hint, muted), line(body.bottom()));
        }
        for (i, row) in rows.iter().enumerate().skip(start).take(count) {
            let rect = line(body.y);
            if self.busy {
                frame.render_widget(Line::styled(row.title.as_str(), muted), rect);
            } else {
                state.panel_item(frame, rect, Control::ReadRow(i), &row.title, i == selected);
            }
            body.y += 1;
            if i == selected && show_excerpt {
                let info = if app == App::Notes && row.info.width() > usize::from(body.width) {
                    row.info.split(" · ").next().unwrap_or_default()
                } else {
                    &row.info
                };
                frame.render_widget(Line::styled(info, muted), line(body.y));
                body.y += 1;
            }
        }
    }
}
