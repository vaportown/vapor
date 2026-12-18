// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Searching is temporary. Keep the original index or reading position intact
//! while the person searches another thread, reads a result and returns.
use super::{Answer, Control, Request, Shared, Step, ThreadPages, TuiState, clean, color};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use std::cell::Cell;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vapor_proto::{
    search::{ForumMatches, ForumMode},
    surface,
};

// Leave room for a description even when a long title would fill the row.
fn compact_result(title: &str, snippet: &str, width: usize) -> String {
    fn fit(text: &str, limit: usize) -> String {
        if text.width() <= limit {
            return text.into();
        }
        let mut room = limit.saturating_sub(1);
        let mut label = String::new();
        for part in text.graphemes(true) {
            let Some(left) = room.checked_sub(part.width()) else {
                break;
            };
            label.push_str(part);
            room = left;
        }
        label.push('…');
        label
    }
    if width == 0 {
        return String::new();
    }
    if snippet.is_empty() {
        return fit(title, width);
    }
    if title.width() + snippet.width() + 2 <= width {
        return format!("{title}  {snippet}");
    }
    if width < 12 {
        return fit(title, width);
    }
    let title = fit(title, width / 2);
    let remaining = width.saturating_sub(title.width() + 2);
    format!("{title}  {}", fit(snippet, remaining))
}

#[derive(Clone, PartialEq, Eq)]
pub struct Query {
    pub host_id: String,
    pub project: String,
    pub text: String,
    pub semantic: bool,
}

#[derive(Clone, Default)]
pub(super) struct Finder {
    edit: Option<Query>,
    invalid: bool,
    results: Option<Results>,
}

#[derive(Clone)]
struct Results {
    query: Query,
    matches: Option<ForumMatches>,
    selected: usize,
    list: super::PanelList,
    waiting: bool,
    failed: bool,
    opened: Option<ThreadPages>,
    jump: Cell<bool>,
}

impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forum query").finish_non_exhaustive()
    }
}
impl std::fmt::Debug for Finder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forum search").finish_non_exhaustive()
    }
}

impl Shared {
    // spec[impl forum.page.search]
    fn search(&mut self, query: Query) {
        self.forum.find.results = Some(Results {
            query: query.clone(),
            matches: None,
            waiting: true,
            failed: false,
            opened: None,
            selected: 0,
            list: super::PanelList::default(),
            jump: Cell::new(false),
        });
        self.next = Some(Request::Search(query));
    }

    pub(super) fn open_result(&mut self, index: usize) {
        let Some(r) = &mut self.forum.find.results else {
            return;
        };
        let Some(hit) = r.matches.as_ref().and_then(|m| m.hits.get(index)) else {
            return;
        };
        if r.waiting || r.opened.is_some() || self.next.is_some() {
            return;
        }
        r.selected = index;
        r.waiting = true;
        r.failed = false;
        self.next = Some(Request::Post {
            project: r.query.project.clone(),
            thread: hit.thread_id.clone(),
            start: vapor_proto::ForumPageCursor {
                post: hit.id.clone(),
                offset: 0,
            },
        });
    }

    pub(super) fn find_key(&mut self, key: Key, wheel: bool) -> bool {
        if !self.forum.loaded || self.changing_tabs() {
            return false;
        }
        let f = &mut self.forum.find;
        if key == Key::Char('/') {
            let Some(owner) = &self.owner else {
                return false;
            };
            f.invalid = false;
            f.edit = Some(
                f.results
                    .as_ref()
                    .map(|r| r.query.clone())
                    .unwrap_or_else(|| Query {
                        host_id: owner.subject.host_id.clone(),
                        project: owner.project.clone(),
                        text: String::new(),
                        semantic: false,
                    }),
            );
            return true;
        }
        let Some(r) = &mut f.results else {
            return false;
        };
        if key == Key::Esc {
            if matches!(
                self.pending.as_deref(),
                Some(Request::Search(_) | Request::Post { .. })
            ) {
                self.pending = None;
            }
            if matches!(self.next, Some(Request::Search(_) | Request::Post { .. })) {
                self.next = None;
            }
            if r.opened.take().is_some() || (r.waiting && r.matches.is_some()) {
                r.waiting = false;
            } else {
                f.results = None;
            }
            return true;
        }
        if r.waiting {
            return crate::scroll::page_key(key)
                || matches!(key, Key::Down | Key::Up | Key::Enter | Key::Char('m' | 'r'));
        }
        match key {
            Key::Enter if r.opened.is_none() => {
                let index = r.selected;
                self.open_result(index);
                return true;
            }
            Key::Enter => return true,
            Key::Char('m' | 'r') => {
                let mut query = r.query.clone();
                if key == Key::Char('m') {
                    query.semantic = !query.semantic;
                }
                self.search(query);
                return true;
            }
            _ => {}
        }
        if let Some(view) = &r.opened {
            match view.step(key) {
                None => return false,
                Some(Step::Fetch(Some(start))) if self.next.is_none() => {
                    r.waiting = true;
                    self.next = Some(Request::Post {
                        project: r.query.project.clone(),
                        thread: view.id.clone(),
                        start,
                    });
                }
                _ => {}
            }
        } else {
            let count = r.matches.as_ref().map_or(0, |m| m.hits.len());
            let Some(to) = r.list.navigate(key, wheel, r.selected, count) else {
                return false;
            };
            r.selected = to;
            r.failed = false;
        }
        true
    }

    pub(super) fn find_edit(&mut self, key: Key, mods: Mods) {
        let f = &mut self.forum.find;
        let Some(q) = &mut f.edit else { return };
        match key {
            Key::Esc => f.edit = None,
            Key::Tab => q.semantic = !q.semantic,
            Key::Backspace => {
                q.text.pop();
                f.invalid = false;
            }
            Key::Char('u') if mods == Mods::CONTROL => {
                q.text.clear();
                f.invalid = false;
            }
            Key::Enter if !q.text.trim().is_empty() => {
                let mut q = f.edit.take().unwrap();
                q.text = q.text.trim().into();
                if matches!(
                    self.pending.as_deref(),
                    Some(Request::Post { .. } | Request::Search(_))
                ) {
                    self.pending = None;
                }
                self.search(q)
            }
            Key::Char(c) if mods.is_empty() || mods == Mods::SHIFT => f.append(&c.to_string()),
            _ => {}
        }
    }
}

impl Finder {
    pub(super) fn visible_thread<'a>(
        &'a self,
        base: Option<&'a ThreadPages>,
    ) -> Option<&'a ThreadPages> {
        match &self.results {
            None => base,
            Some(r) if !r.waiting => r.opened.as_ref(),
            Some(_) => None,
        }
    }

    pub(super) fn row(&self, id: &str) -> Option<usize> {
        self.results
            .as_ref()?
            .matches
            .as_ref()?
            .hits
            .iter()
            .position(|hit| hit.id == id)
    }

    pub(super) fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub(super) fn append(&mut self, text: &str) {
        let Some(q) = &mut self.edit else { return };
        self.invalid = q.text.len().saturating_add(text.len()) > 512 || clean(text, false) != text;
        if !self.invalid {
            q.text.push_str(text);
        }
    }

    pub(super) fn finish(&mut self, request: &Request, answer: Option<Answer>) {
        let Some(r) = &mut self.results else { return };
        r.waiting = false;
        match (request, answer) {
            (Request::Search(q), Some(Answer::Matches(m)))
                if *q == r.query
                    && m.project == q.project
                    && m.host_id == q.host_id
                    && (q.semantic || m.mode == ForumMode::Lexical)
                    && m.hits.len() <= 50
                    && m.hits.iter().all(|h| {
                        vapor_proto::valid_forum_post_id(&h.id)
                            && !h.thread_id.is_empty()
                            && h.thread_id.len() <= 256
                            && !h.thread_id.chars().any(char::is_control)
                    }) =>
            {
                r.matches = Some(m);
            }
            (
                Request::Post {
                    project,
                    thread,
                    start,
                },
                answer,
            ) => {
                let initial = r.opened.is_none();
                if let Some(Answer::Forum(node)) = answer
                    && project == &r.query.project
                    && ThreadPages::receive(&mut r.opened, thread, Some(start), node)
                {
                    r.jump.set(initial);
                } else {
                    r.opened = None;
                    r.failed = true;
                }
            }
            _ => r.failed = true,
        }
    }

    // Consume just the toolbar row for normal browsing. While searching, render
    // the complete temporary view instead, leaving the underlying scroll alone.
    pub(super) fn draw(
        &self,
        state: &TuiState,
        frame: &mut Frame,
        mut area: Rect,
        loaded: bool,
        thread: bool,
    ) -> Option<Rect> {
        if !loaded || area.is_empty() {
            return Some(area);
        }
        let muted = Style::new().fg(color(surface::MUTED));
        let mut row = Rect::new(area.x, area.y, area.width, 1);
        let button = |frame: &mut Frame, row: &mut Rect, label: &str, key| {
            let width = (label.len() as u16).min(row.width);
            state.panel_item(
                frame,
                Rect { width, ..*row },
                Control::FindKey(key),
                label,
                false,
            );
            row.x += width;
            row.width -= width;
        };
        if let Some(edit) = &self.edit {
            if area.height > 1 {
                button(
                    frame,
                    &mut row,
                    if edit.semantic {
                        "Tab Meaning "
                    } else {
                        "Tab Text "
                    },
                    Key::Tab,
                );
                button(frame, &mut row, "Enter find", Key::Enter);
                row = Rect::new(area.x, area.y + 1, area.width, 1);
            }
            let tail = super::reader::tail(&edit.text, area.width.saturating_sub(3));
            frame.render_widget(Line::raw(format!("/ {tail}▏")), row);
            if area.height > 2 && self.invalid {
                frame.render_widget(
                    Line::styled("Use one line up to 512 bytes", muted),
                    Rect {
                        y: area.y + 2,
                        ..row
                    },
                );
            }
            return None;
        }
        let Some(r) = &self.results else {
            if area.height > 1 {
                button(
                    frame,
                    &mut row,
                    state.panel_hint("/ Search ", "Search  "),
                    Key::Char('/'),
                );
                if thread {
                    button(
                        frame,
                        &mut row,
                        state.panel_hint("Esc threads", "Threads"),
                        Key::Esc,
                    );
                    state.full_forum_button(frame, row);
                }
                area.y += 1;
                area.height -= 1;
            }
            return Some(area);
        };
        // The shortest expanded panel has two body rows. Reserve one for
        // the selection, even while a failed open offers a retry.
        let compact = area.height <= 2 && r.opened.is_none();
        if !compact && area.height > 1 {
            let mode = if r.query.semantic {
                state.panel_hint("m Text", "Text")
            } else {
                state.panel_hint("m Meaning", "Meaning")
            };
            let back = if r.opened.is_some()
                && usize::from(row.width) < "Esc back / Edit  f Full".len() + mode.len()
            {
                "Esc "
            } else {
                "Esc back "
            };
            button(frame, &mut row, state.panel_hint(back, "Back  "), Key::Esc);
            button(
                frame,
                &mut row,
                state.panel_hint("/ Edit ", "Edit  "),
                Key::Char('/'),
            );
            button(frame, &mut row, mode, Key::Char('m'));
            if r.opened.is_some() {
                state.full_forum_button(frame, row);
            }
            area.y += 1;
            area.height -= 1;
        }
        if let Some(view) = &r.opened {
            let jump = r.jump.replace(false).then_some(r.query.text.as_str());
            view.draw(frame, area, jump, r.waiting, state.panel_shortcuts());
            return None;
        }
        let status = if r.waiting {
            if r.matches.is_some() {
                "Opening post…".into()
            } else {
                "Searching…".into()
            }
        } else if r.failed {
            if r.matches.is_some() {
                state
                    .panel_hint("Post unavailable · Enter retry", "Post unavailable")
                    .into()
            } else {
                state
                    .panel_hint("Search unavailable · r retry", "Search unavailable")
                    .into()
            }
        } else if let Some(m) = &r.matches {
            let mode = match m.mode {
                ForumMode::Lexical if r.query.semantic => "Text (fallback)",
                ForumMode::Lexical => "Text",
                ForumMode::Semantic => "Meaning",
            };
            let note = if m.partial && m.hits.is_empty() {
                state.panel_hint(" · Partial · r refresh", " · Partial")
            } else if m.partial {
                " · Partial"
            } else if m.hits.is_empty() {
                " · No posts"
            } else {
                ""
            };
            format!("{mode}{note} · {}", r.query.text)
        } else {
            return None;
        };
        let hits = r.matches.as_ref().map_or(0, |m| m.hits.len());
        if area.height > 1 || hits == 0 {
            let header = Rect { height: 1, ..area };
            if compact && hits > 0 && !r.waiting {
                let (key, label) = if r.failed {
                    (Key::Enter, state.panel_hint("Enter retry", "Retry"))
                } else {
                    (Key::Char('/'), status.as_str())
                };
                let label = format!("{}/{hits} · {label}", r.selected + 1);
                state.panel_item(frame, header, Control::FindKey(key), &label, false);
            } else {
                frame.render_widget(Line::styled(status, muted), header);
            }
            area.y += 1;
            area.height -= 1;
        }
        let m = r.matches.as_ref()?;
        let slots = usize::from(area.height);
        let stride = if slots >= 4 { 2 } else { 1 };
        let count = slots / stride;
        let start = r.list.reveal(r.selected, m.hits.len(), count);
        for (y, (i, hit)) in m
            .hits
            .iter()
            .enumerate()
            .skip(start)
            .take(count)
            .enumerate()
        {
            let rect = Rect::new(area.x, area.y + (y * stride) as u16, area.width, 1);
            let title = clean(&hit.title, false);
            let snippet = clean(&hit.snippet, false);
            let label = if stride == 1 {
                compact_result(&title, &snippet, usize::from(area.width))
            } else {
                title
            };
            state.panel_item(
                frame,
                rect,
                Control::Result(hit.id.clone()),
                &label,
                i == r.selected,
            );
            if stride > 1 {
                let detail = Rect {
                    y: rect.y + 1,
                    ..rect
                };
                frame.render_widget(Line::styled(snippet, muted), detail);
                state.record(
                    detail,
                    crate::pointer::WidgetId::Panel(Control::Result(hit.id.clone())),
                );
            }
        }
        None
    }
}

#[test]
fn compact_forum_title_and_caption_fit_without_cutting_a_character() {
    for width in 0..=40 {
        let row = compact_result("A long harbor walk", "Drawing · Camp to Cove", width);
        assert!(row.width() <= width, "{width} {row}");
    }
    let row = compact_result("Cove 1", "東京 e\u{301} 👩\u{200d}🚀 harbor", 18);
    assert!(row.contains("東京 e\u{301}") && row.ends_with('…'), "{row}");
    assert_eq!(compact_result("Cove 1", "Map of the island", 10), "Cove 1");
}
