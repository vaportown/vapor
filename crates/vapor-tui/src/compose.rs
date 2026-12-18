// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Terminal editing state. The draft is always the Markdown that will be sent.
//! Positions are byte offsets in that draft. Decorations never replace its text.
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
};

use crossterm::event::{KeyCode, KeyModifiers as Mods};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

pub use vapor_core::dispatch::MAX_WRITING_BYTES as MAX_BODY_BYTES;
const HISTORY_STEPS: usize = 64;
const HISTORY_BYTES: usize = 8 << 20;
const PASTE_BYTES: usize = 2_000;
const PASTE_LINES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Chip,
    Image,
    Fold,
}

#[derive(Debug, Clone)]
struct Token {
    span: Range<usize>,
    label: String,
    kind: Kind,
}

#[derive(Debug, Clone, Default)]
struct Fragment {
    text: String,
    tokens: Vec<Token>,
}

impl Fragment {
    fn parsed(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            tokens: decorations(text),
        }
    }
    fn weight(&self) -> usize {
        self.text.len()
            + self
                .tokens
                .iter()
                .map(|t| size_of::<Token>() + t.label.len())
                .sum::<usize>()
    }
}

#[derive(Debug, Clone)]
struct Edit {
    start: usize,
    old: Fragment,
    new: Fragment,
    before: usize,
    after: usize,
}

impl Edit {
    fn weight(&self) -> usize {
        self.old.weight() + self.new.weight()
    }
}

/// Sparse visual-row starts keep navigation and repaint near a long draft's caret local.
/// Changes invalidate the nearest preceding checkpoint as well, since a combining
/// character or a wrap can change the grapheme before the edited offset.
#[derive(Debug, Clone, Default)]
struct RowIndex {
    width: u16,
    body_len: usize,
    starts: Vec<(usize, usize)>, // (draft byte offset, visual row)
}

impl RowIndex {
    fn invalidate(&mut self, at: usize, body_len: usize) {
        let keep = self
            .starts
            .partition_point(|&(byte, _)| byte < at)
            .saturating_sub(1);
        self.starts.truncate(keep);
        self.body_len = body_len;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineTone {
    #[default]
    Plain,
    Heading,
    Code,
}

/// Leading ATX headings and fenced code are styled without changing Markdown.
/// Keep transitions, not copies of each line. Repaint reuses the scanned prefix;
/// an edit invalidates its physical line and later lines.
#[derive(Debug, Clone, Default)]
struct MarkdownLines {
    next: usize,
    body_len: usize,
    tones: Vec<(usize, LineTone)>,
    fences: Vec<(usize, Option<(u8, usize)>)>,
}

impl MarkdownLines {
    fn invalidate(&mut self, start: usize, len: usize) {
        self.next = self.next.min(start);
        self.tones
            .truncate(self.tones.partition_point(|p| p.0 < start));
        self.fences
            .truncate(self.fences.partition_point(|p| p.0 <= start));
        self.body_len = len;
    }

    fn at(&mut self, body: &str, byte: usize) -> LineTone {
        if self.body_len != body.len() {
            *self = Self {
                body_len: body.len(),
                ..Self::default()
            };
        }
        let mut open = self.fences.last().and_then(|p| p.1);
        while self.next < body.len() && self.next <= byte {
            let start = self.next;
            let line = body[start..]
                .split_inclusive('\n')
                .next()
                .expect("nonempty suffix");
            self.next += line.len();
            let mark = fence(line);
            let was = open;
            let tone = if let Some((marker, count)) = open {
                if mark
                    .is_some_and(|(m, n, rest)| m == marker && n >= count && rest.trim().is_empty())
                {
                    open = None;
                }
                LineTone::Code
            } else if let Some((m, n, _)) =
                mark.filter(|(m, _, info)| *m != b'`' || !info.contains('`'))
            {
                open = Some((m, n));
                LineTone::Code
            } else {
                let trimmed = line.trim_start_matches(' ');
                let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
                let suffix = &trimmed[hashes..];
                if line.len() - trimmed.len() <= 3
                    && (1..=6).contains(&hashes)
                    && (suffix.is_empty() || suffix.starts_with([' ', '\t', '\n']))
                {
                    LineTone::Heading
                } else {
                    LineTone::Plain
                }
            };
            if open != was {
                self.fences.push((self.next, open));
            }
            if self.tones.last().map_or(LineTone::Plain, |p| p.1) != tone {
                self.tones.push((start, tone));
            }
        }
        if byte == body.len() && body.ends_with('\n') {
            return if open.is_some() {
                LineTone::Code
            } else {
                LineTone::Plain
            };
        }
        let i = self.tones.partition_point(|p| p.0 <= byte);
        i.checked_sub(1)
            .map_or(LineTone::Plain, |i| self.tones[i].1)
    }
}

enum Seek {
    Byte(usize),
    Row(usize),
}

#[derive(Debug, Clone, Copy, Default)]
struct Viewport {
    width: u16,
    height: u16,
    top: usize,
    detached: bool,
    more: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ComposerEdit {
    // An undo or a reopened composer can have the same text as a sent draft.
    pub(crate) revision: u64,
    cursor: usize,
    known_len: usize,
    rows: RefCell<RowIndex>,
    viewport: Cell<Viewport>,
    markdown: RefCell<MarkdownLines>,
    preferred_column: Option<usize>,
    tokens: Vec<Token>,
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct EditorView {
    pub lines: Vec<String>,
    pub source_offsets: Vec<usize>,
    pub tones: Vec<LineTone>,
    /// Display cells relative to the visible rows. The row is u16::MAX
    /// while the wheel has scrolled the insertion point off screen.
    pub caret: (u16, u16),
}

impl ComposerEdit {
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Leave literal Markdown visible, including URLs that the prompt folds into chips.
    pub(crate) fn literal(body: &str) -> Self {
        Self {
            cursor: body.len(),
            known_len: body.len(),
            ..Self::default()
        }
    }

    pub fn reset(&mut self, body: &str) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            cursor: body.len(),
            known_len: body.len(),
            tokens: decorations(body),
            ..Self::default()
        };
    }

    pub(crate) fn sync(&mut self, body: &str) {
        if self.known_len != body.len() || !body.is_char_boundary(self.cursor) {
            self.reset(body);
        }
    }

    fn token_at(&self, byte: usize) -> Option<&Token> {
        let i = self.tokens.partition_point(|t| t.span.end <= byte);
        self.tokens.get(i).filter(|t| t.span.contains(&byte))
    }

    // spec[impl compose.chip.inline]
    fn expanded(&self, range: Range<usize>) -> Range<usize> {
        if range.is_empty() {
            return range;
        }
        let start = self
            .token_at(range.start)
            .map_or(range.start, |t| t.span.start);
        let end = self
            .token_at(range.end - 1)
            .map_or(range.end, |t| t.span.end);
        start..end
    }

    // Apply a replacement without making another history entry. Token positions in
    // both fragments are relative to their fragment, so unrelated edits need no snapshots.
    fn swap(&mut self, body: &mut String, range: Range<usize>, fragment: &Fragment) -> Fragment {
        self.viewport.get_mut().detached = false;
        let first = self.tokens.partition_point(|t| t.span.end <= range.start);
        let last = self.tokens.partition_point(|t| t.span.start < range.end);
        let mut removed: Vec<_> = self.tokens.drain(first..last).collect();
        for token in &mut removed {
            token.span = token.span.start - range.start..token.span.end - range.start;
        }
        for token in &mut self.tokens[first..] {
            token.span = token.span.start - range.len() + fragment.text.len()
                ..token.span.end - range.len() + fragment.text.len();
        }
        self.tokens.splice(
            first..first,
            fragment.tokens.iter().cloned().map(|mut token| {
                token.span = token.span.start + range.start..token.span.end + range.start;
                token
            }),
        );
        if removed
            .iter()
            .chain(fragment.tokens.iter())
            .any(|t| t.kind == Kind::Image)
        {
            for (i, image) in self
                .tokens
                .iter_mut()
                .filter(|t| t.kind == Kind::Image)
                .enumerate()
            {
                image.label = format!("[image {}]", i + 1);
            }
        }
        let range_start = range.start;
        let line_start = body[..range_start].rfind('\n').map_or(0, |i| i + 1);
        self.markdown
            .get_mut()
            .invalidate(line_start, body.len() - range.len() + fragment.text.len());
        let old = body[range.clone()].to_owned();
        body.replace_range(range, &fragment.text);
        self.revision = self.revision.wrapping_add(1);
        self.known_len = body.len();
        self.rows.get_mut().invalidate(range_start, body.len());
        self.preferred_column = None;
        Fragment {
            text: old,
            tokens: removed,
        }
    }

    fn edit(&mut self, body: &mut String, range: Range<usize>, new: Fragment) -> bool {
        if body.len() - range.len() + new.text.len() > MAX_BODY_BYTES {
            return false;
        }
        let start = range.start;
        let before = self.cursor;
        let old = self.swap(body, range, &new);
        let end = start + new.text.len();
        // Combining text on the right can join an inserted character into one grapheme.
        let mut segment = GraphemeCursor::new(end, body.len(), true);
        self.cursor = if segment.is_boundary(body, 0).unwrap_or(true) {
            end
        } else {
            segment
                .next_boundary(body, 0)
                .ok()
                .flatten()
                .unwrap_or(body.len())
        };
        self.redo.clear();
        self.undo.push_back(Edit {
            start,
            old,
            new,
            before,
            after: self.cursor,
        });
        let mut bytes: usize = self.undo.iter().map(Edit::weight).sum();
        while self.undo.len() > HISTORY_STEPS || bytes > HISTORY_BYTES {
            bytes -= self
                .undo
                .pop_front()
                .expect("history exceeded a bound")
                .weight();
        }
        true
    }

    /// Refuse an oversized edit as a whole. No partial multibyte character or chip is kept.
    pub fn insert(&mut self, body: &mut String, text: &str) -> bool {
        self.sync(body);
        if !valid_text(text) || text.len() > MAX_BODY_BYTES.saturating_sub(body.len()) {
            return false;
        }
        text.is_empty()
            || self.edit(
                body,
                self.cursor..self.cursor,
                Fragment {
                    text: text.to_owned(),
                    tokens: vec![],
                },
            )
    }

    pub fn chip(&mut self, body: &mut String, label: &str, markdown: &str) -> bool {
        self.sync(body);
        if markdown.is_empty()
            || !valid_text(markdown)
            || label.is_empty()
            || label.len() > 512
            || label.chars().any(char::is_control)
            || markdown.len() > MAX_BODY_BYTES.saturating_sub(body.len())
        {
            return false;
        }
        let token = Token {
            span: 0..markdown.len(),
            label: label.to_owned(),
            kind: if markdown.starts_with("![") && markdown.contains("](att:") {
                Kind::Image
            } else {
                Kind::Chip
            },
        };
        self.edit(
            body,
            self.cursor..self.cursor,
            Fragment {
                text: markdown.to_owned(),
                tokens: vec![token],
            },
        )
    }

    // spec[impl compose.paste.long-fenced]
    pub fn paste(&mut self, body: &mut String, text: &str) -> bool {
        self.sync(body);
        // Even entirely CRLF input loses at most half its bytes to normalization.
        if text.len() > 2 * MAX_BODY_BYTES {
            return false;
        }
        let mut normalized = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    normalized.push('\n');
                }
                '\n' | '\t' => normalized.push(ch),
                c if !c.is_control() => normalized.push(c),
                _ => {}
            }
            if normalized.len() > MAX_BODY_BYTES.saturating_sub(body.len()) {
                return false;
            }
        }
        let lines = normalized.lines().count().max(1);
        if normalized.len() < PASTE_BYTES && lines < PASTE_LINES {
            if normalized.is_empty() {
                return true;
            }
            let mut fragment = Fragment {
                text: normalized,
                tokens: Vec::new(),
            };
            if fragment.text.contains("](att:") || fragment.text.contains("](vapor://") {
                // The surrounding Markdown determines whether this is a real chip or
                // an example in a code span. Image numbers also belong to the whole writing.
                let mut combined = String::with_capacity(body.len() + fragment.text.len());
                combined.push_str(&body[..self.cursor]);
                combined.push_str(&fragment.text);
                combined.push_str(&body[self.cursor..]);
                let end = self.cursor + fragment.text.len();
                fragment.tokens = decorations(&combined)
                    .into_iter()
                    .filter_map(|mut token| {
                        if token.span.start < self.cursor || token.span.end > end {
                            return None;
                        }
                        token.span = token.span.start - self.cursor..token.span.end - self.cursor;
                        Some(token)
                    })
                    .collect();
            }
            return self.edit(body, self.cursor..self.cursor, fragment);
        }
        let longest = normalized
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0);
        let fence_len = (longest + 1).max(3);
        let leading = self.cursor != 0 && !body[..self.cursor].ends_with('\n');
        let separator = !normalized.ends_with('\n');
        let size =
            usize::from(leading) + 2 * fence_len + 6 + normalized.len() + usize::from(separator);
        if size > MAX_BODY_BYTES.saturating_sub(body.len()) {
            return false;
        }
        let fence = "`".repeat(fence_len);
        let mut text = String::with_capacity(size);
        if leading {
            text.push('\n');
        }
        text.push_str(&fence);
        text.push_str("text\n");
        text.push_str(&normalized);
        if separator {
            text.push('\n');
        }
        text.push_str(&fence);
        text.push('\n');
        let token = Token {
            span: 0..text.len(),
            label: paste_label(lines),
            kind: Kind::Fold,
        };
        self.edit(
            body,
            self.cursor..self.cursor,
            Fragment {
                text,
                tokens: vec![token],
            },
        )
    }

    pub fn replace_body(&mut self, body: &mut String, text: &str) -> bool {
        self.sync(body);
        if text.len() > MAX_BODY_BYTES || !valid_text(text) {
            return false;
        }
        if body == text {
            return true;
        }
        self.edit(body, 0..body.len(), Fragment::parsed(text))
    }

    pub fn remove_range(&mut self, body: &mut String, range: Range<usize>) -> bool {
        self.sync(body);
        if body.get(range.clone()).is_none() {
            return false;
        }
        range.is_empty() || self.edit(body, self.expanded(range), Fragment::default())
    }

    fn history(&mut self, body: &mut String, redo: bool) {
        let edit = if redo {
            self.redo.pop()
        } else {
            self.undo.pop_back()
        };
        let Some(edit) = edit else { return };
        let (from, to) = if redo {
            (&edit.old, &edit.new)
        } else {
            (&edit.new, &edit.old)
        };
        let range = edit.start..edit.start + from.text.len();
        if body.get(range.clone()) != Some(from.text.as_str()) {
            self.reset(body);
            return;
        }
        self.swap(body, range, to);
        self.cursor = if redo { edit.after } else { edit.before };
        if redo {
            self.undo.push_back(edit);
        } else {
            self.redo.push(edit);
        }
    }

    fn step(&self, body: &str, at: usize, right: bool) -> usize {
        if right {
            if let Some(token) = self.token_at(at) {
                return token.span.end;
            }
            let i = self.tokens.partition_point(|t| t.span.end <= at);
            let end = self.tokens.get(i).map_or(body.len(), |t| t.span.start);
            at + body[at..end].graphemes(true).next().map_or(0, str::len)
        } else {
            if at == 0 {
                return 0;
            }
            if let Some(token) = self.token_at(at - 1) {
                return token.span.start;
            }
            let i = self.tokens.partition_point(|t| t.span.end <= at);
            let start = i.checked_sub(1).map_or(0, |i| self.tokens[i].span.end);
            at - body[start..at]
                .graphemes(true)
                .next_back()
                .map_or(0, str::len)
        }
    }

    fn word(&self, body: &str, right: bool) -> usize {
        let mut at = self.cursor;
        let mut seen = None;
        loop {
            let next = self.step(body, at, right);
            if next == at {
                break;
            }
            let part = &body[at.min(next)..at.max(next)];
            let token = self.token_at(at.min(next)).is_some();
            let ch = part.chars().next().unwrap();
            let class = if token {
                3
            } else if ch.is_whitespace() {
                0
            } else if ch.is_alphanumeric() || ch == '_' {
                1
            } else {
                2
            };
            if let Some(old) = seen
                && (class != old || token)
            {
                break;
            }
            if class != 0 {
                seen = Some(class);
            }
            at = next;
        }
        at
    }
}
fn valid_text(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}
fn paste_label(lines: usize) -> String {
    format!(
        "[pasted {lines} {}]",
        if lines == 1 { "line" } else { "lines" }
    )
}

#[derive(Clone, Copy)]
enum Mark<'a> {
    Boundary(usize),
    Ink(usize, &'a str),
    Spaces(usize, usize),
}

impl ComposerEdit {
    /// A streaming layout. Motion does not copy the draft, and rendering allocates
    /// only the visible rows, even when a writing has a million one-byte characters.
    fn walk(
        &self,
        body: &str,
        width: u16,
        seek: Seek,
        mut visitor: impl FnMut(usize, usize, Mark<'_>) -> bool,
    ) {
        let mut index = self.rows.borrow_mut();
        if index.width != width || index.body_len != body.len() {
            index.starts.clear();
            index.width = width;
            index.body_len = body.len();
        }
        let before = index.starts.partition_point(|&(byte, row)| match seek {
            Seek::Byte(b) => byte <= b,
            Seek::Row(r) => row <= r,
        });
        let (mut offset, mut row) = before.checked_sub(1).map_or((0, 0), |i| index.starts[i]);
        let mut col = 0;
        let width = usize::from(width.max(1));
        let mut visit = |row: usize, col: usize, mark: Mark<'_>| {
            if col == 0
                && let Mark::Boundary(byte) = mark
                && row.saturating_sub(index.starts.last().map_or(0, |p| p.1)) >= 32
            {
                index.starts.push((byte, row));
            }
            visitor(row, col, mark)
        };
        let tokens = if self.known_len == body.len() {
            self.tokens.as_slice()
        } else {
            &[]
        };
        let mut token_i = tokens.partition_point(|t| t.span.end <= offset);
        while offset < body.len() {
            let token = tokens.get(token_i);
            let (unit, end) = if let Some(t) = token.filter(|t| t.span.start == offset) {
                token_i += 1;
                (t.label.as_str(), t.span.end)
            } else {
                let limit = token.map_or(body.len(), |t| t.span.start);
                let Some(g) = body
                    .get(offset..limit)
                    .and_then(|s| s.graphemes(true).next())
                else {
                    return;
                };
                (g, offset + g.len())
            };
            if unit == "\n" {
                if !visit(row, col.min(width - 1), Mark::Boundary(offset)) {
                    return;
                }
                row += 1;
                col = 0;
            } else {
                for (i, glyph) in unit.graphemes(true).enumerate() {
                    let tab = glyph == "\t";
                    let mut cells = if tab { 4 - (col % 4) } else { glyph.width() };
                    if col > 0 && col + cells > width {
                        row += 1;
                        col = 0;
                        if tab {
                            cells = 4;
                        }
                    }
                    if i == 0 && !visit(row, col.min(width - 1), Mark::Boundary(offset)) {
                        return;
                    }
                    let (mark, cells) = if tab {
                        let n = cells.min(width);
                        (Mark::Spaces(offset, n), n)
                    } else if cells > width {
                        (Mark::Ink(offset, "�"), 1)
                    } else {
                        (Mark::Ink(offset, glyph), cells)
                    };
                    if !visit(row, col, mark) {
                        return;
                    }
                    col += cells;
                }
            }
            offset = end;
        }
        if col >= width {
            row += 1;
            col = 0;
        }
        visit(row, col, Mark::Boundary(body.len()));
    }

    fn position(&self, body: &str, width: u16, byte: usize) -> (usize, usize) {
        let mut position = (0, 0);
        self.walk(body, width, Seek::Byte(byte), |row, col, mark| {
            if let Mark::Boundary(offset) = mark {
                position = (row, col);
                if offset >= byte {
                    return false;
                }
            }
            true
        });
        position
    }

    fn move_row(&mut self, body: &str, width: u16, dir: i32, end: Option<bool>) {
        let (row, current) = self.position(body, width, self.cursor);
        if dir < 0 && row == 0 {
            return;
        }
        let target = row.saturating_add_signed(dir as isize);
        let col = match end {
            Some(false) => 0,
            Some(true) => usize::MAX,
            None => *self.preferred_column.get_or_insert(current),
        };
        let mut found = None;
        let mut previous = None;
        self.walk(body, width, Seek::Row(target), |r, c, mark| {
            let Mark::Boundary(byte) = mark else {
                return true;
            };
            if r < target {
                previous = Some(byte);
                return true;
            }
            if r > target {
                // A long atomic display label can occupy entire rows without a caret.
                // Cross it in the requested direction instead of repeatedly hitting a dead end.
                if found.is_none() {
                    found = if dir > 0 {
                        Some(byte)
                    } else if dir < 0 {
                        previous
                    } else {
                        None
                    };
                }
                return false;
            }
            if c <= col || found.is_none() {
                found = Some(byte);
            }
            c < col
        });
        if let Some(byte) = found {
            self.cursor = byte;
        } else if dir > 1 {
            self.cursor = body.len();
        }
    }

    /// Wheel reading never moves the byte where typing or dictation resumes.
    pub(crate) fn wheel(&self, body: &str, key: KeyCode) {
        let mut view = self.viewport.get();
        if view.width == 0 || view.height == 0 {
            return;
        }
        if key == KeyCode::Up {
            view.top = view.top.saturating_sub(1);
        } else {
            let last = (self.position(body, view.width, body.len()).0 + 1)
                .saturating_sub(usize::from(view.height));
            view.top = (view.top + 1).min(last);
        }
        view.detached = true;
        self.viewport.set(view);
    }

    pub(crate) fn scroll_hint(&self) -> &'static str {
        let view = self.viewport.get();
        match (view.top > 0, view.more) {
            (true, true) => " ↑↓ ",
            (true, false) => " ↑ ",
            (false, true) => " ↓ ",
            (false, false) => "",
        }
    }

    // spec[impl compose.editor.round-trip]
    pub fn view(&self, body: &str, width: u16, height: u16) -> EditorView {
        if width == 0 || height == 0 {
            return EditorView {
                lines: vec![],
                source_offsets: vec![],
                tones: vec![],
                caret: (0, 0),
            };
        }
        let at = if self.known_len == body.len() {
            self.cursor
        } else {
            body.len()
        };
        let (row, col) = self.position(body, width, at);
        let previous = self.viewport.get();
        let detached = previous.detached && previous.width == width && previous.height == height;
        let top = if detached {
            previous.top
        } else {
            (row + 1).saturating_sub(usize::from(height))
        };
        let mut more = false;
        let mut lines = Vec::new();
        let mut source_offsets = Vec::new();
        self.walk(body, width, Seek::Row(top), |r, _, mark| {
            if r >= top + usize::from(height) {
                more = true;
                return false;
            }
            if r < top {
                return true;
            }
            if lines.len() <= r - top {
                let byte = match mark {
                    Mark::Ink(byte, _) | Mark::Spaces(byte, _) | Mark::Boundary(byte) => byte,
                };
                source_offsets.push(byte);
                lines.push(String::new());
            }
            let line = &mut lines[r - top];
            match mark {
                Mark::Ink(_, s) => line.push_str(s),
                Mark::Spaces(_, n) => line.extend(std::iter::repeat_n(' ', n)),
                Mark::Boundary(_) => {}
            }
            true
        });
        let mut markdown = self.markdown.borrow_mut();
        let tones = source_offsets
            .iter()
            .map(|&byte| markdown.at(body, byte))
            .collect();
        self.viewport.set(Viewport {
            width,
            height,
            top,
            detached,
            more,
        });
        EditorView {
            lines,
            source_offsets,
            tones,
            caret: (
                col as u16,
                row.checked_sub(top)
                    .filter(|r| *r < usize::from(height))
                    .map_or(u16::MAX, |r| r as u16),
            ),
        }
    }

    /// True if the editor owns the key, including motion at the edge and edits at
    /// the byte cap. Send, cancel, external editing and voice retain their outer bindings.
    // spec[impl compose.terminal.edit]
    pub fn key(&mut self, body: &mut String, key: KeyCode, mods: Mods, width: u16) -> bool {
        self.sync(body);
        self.viewport.get_mut().detached = false;
        let control = Mods::CONTROL;
        let word = mods == control || mods == Mods::ALT;
        if !(matches!(
            key,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
        ) && mods.is_empty())
        {
            self.preferred_column = None;
        }
        match key {
            KeyCode::Char('j') if mods == control => {
                self.insert(body, "\n");
            }
            KeyCode::Enter if mods == Mods::ALT || mods == Mods::SHIFT => {
                self.insert(body, "\n");
            }
            KeyCode::Enter if mods.is_empty() => {
                // Explicitly entering a folded block at its leading edge reveals its Markdown.
                let Some(i) = self
                    .tokens
                    .iter()
                    .position(|t| t.kind == Kind::Fold && t.span.start == self.cursor)
                else {
                    return false;
                };
                self.rows.get_mut().invalidate(self.cursor, body.len());
                self.tokens.remove(i);
            }
            KeyCode::Char('z') if mods == control => self.history(body, false),
            KeyCode::Char('y') if mods == control => self.history(body, true),
            KeyCode::Char('z' | 'Z') if mods == (control | Mods::SHIFT) => self.history(body, true),
            KeyCode::Left | KeyCode::Right if word => {
                self.cursor = self.word(body, key == KeyCode::Right)
            }
            KeyCode::Left | KeyCode::Right if mods.is_empty() => {
                self.cursor = self.step(body, self.cursor, key == KeyCode::Right)
            }
            KeyCode::Home | KeyCode::End if mods == control => {
                self.cursor = if key == KeyCode::Home { 0 } else { body.len() }
            }
            KeyCode::Home | KeyCode::End if mods.is_empty() => {
                self.move_row(body, width, 0, Some(key == KeyCode::End))
            }
            KeyCode::Up | KeyCode::Down if mods.is_empty() => {
                self.move_row(body, width, if key == KeyCode::Up { -1 } else { 1 }, None)
            }
            KeyCode::PageUp | KeyCode::PageDown if mods.is_empty() => {
                let delta = i32::from(self.viewport.get().height.saturating_sub(1).max(1));
                self.move_row(
                    body,
                    width,
                    if key == KeyCode::PageUp {
                        -delta
                    } else {
                        delta
                    },
                    None,
                )
            }
            KeyCode::Backspace | KeyCode::Delete if mods.is_empty() || word => {
                let right = key == KeyCode::Delete;
                let other = if word {
                    self.word(body, right)
                } else {
                    self.step(body, self.cursor, right)
                };
                self.remove_range(body, self.cursor.min(other)..self.cursor.max(other));
            }
            KeyCode::Char(c) if !c.is_control() && (mods.is_empty() || mods == Mods::SHIFT) => {
                self.insert(body, c.encode_utf8(&mut [0; 4]));
            }
            _ => return false,
        }
        true
    }
}

/// Recover only Vapor's serialized link forms. Ordinary Markdown links, escaped
/// markup and inline/fenced code stay as the person wrote them.
fn links(line: &str, base: usize, output: &mut Vec<Token>, image: &mut usize) {
    let bytes = line.as_bytes();
    let mut at = 0;
    let mut inline_ticks = None;
    while at < bytes.len() {
        if bytes[at] == b'`' {
            let n = bytes[at..].iter().take_while(|b| **b == b'`').count();
            if inline_ticks == Some(n) {
                inline_ticks = None;
            } else if inline_ticks.is_none() {
                inline_ticks = Some(n);
            }
            at += n;
            continue;
        }
        if inline_ticks.is_some() {
            at += 1;
            continue;
        }
        match bytes[at] {
            b'\\' => {
                at = (at + 2).min(bytes.len());
                continue;
            }
            b'[' => {}
            _ => {
                at += 1;
                continue;
            }
        }
        // Limit lookahead to the supported display label and reference bound. A line
        // of unmatched '[' bytes cannot produce quadratic work on an untrusted paste.
        let limit = (at + 1024).min(bytes.len());
        let mut pos = at + 1;
        while pos < limit && !matches!(bytes[pos], b']' | b'[' | b'\n') {
            if bytes[pos] == b'\\' {
                pos += 1;
            }
            pos += 1;
        }
        if pos + 2 >= limit || &bytes[pos..pos + 2] != b"](" {
            at += 1;
            continue;
        }
        let Some(n) = bytes[pos + 2..limit].iter().position(|b| *b == b')') else {
            at += 1;
            continue;
        };
        let dest = &line[pos + 2..pos + 2 + n];
        let label = &line[at + 1..pos];
        let end = pos + 3 + n;
        let is_image = at > 0 && bytes[at - 1] == b'!' && (at < 2 || bytes[at - 2] != b'\\');
        if label.is_empty()
            || label.len() > 512
            || dest.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            at = end;
            continue;
        }
        if is_image && !dest.starts_with("att:") {
            at = end;
            continue;
        }
        let display = if dest.strip_prefix("att:").is_some_and(|id| !id.is_empty()) {
            if is_image {
                *image += 1;
                format!("[image {}]", *image)
            } else {
                format!("[{label}]")
            }
        } else if ["vapor://trail/", "vapor://writing/", "vapor://recording/"]
            .iter()
            .any(|p| dest.strip_prefix(p).is_some_and(|id| !id.is_empty()))
        {
            format!("[@ {label}]")
        } else {
            at = end;
            continue;
        };
        output.push(Token {
            span: base + at - usize::from(is_image)..base + end,
            label: display,
            kind: if is_image { Kind::Image } else { Kind::Chip },
        });
        at = end;
    }
}

fn fence(line: &str) -> Option<(u8, usize, &str)> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = *trimmed.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let len = trimmed.bytes().take_while(|b| *b == marker).count();
    (len >= 3).then(|| (marker, len, &trimmed[len..]))
}

pub(crate) fn has_attachments(body: &str) -> bool {
    body.contains("](att:")
        && decorations(body)
            .into_iter()
            .any(|token| token.kind != Kind::Fold && body[token.span].contains("](att:"))
}

fn decorations(body: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut open = None;
    let mut offset = 0;
    let mut image = 0;
    for line in body.split_inclusive('\n') {
        let end = offset + line.len();
        let mark = fence(line);
        if let Some((start, payload, marker, n, lines)) = &mut open {
            if mark
                .is_some_and(|(m, len, rest)| m == *marker && len >= *n && rest.trim().is_empty())
            {
                if *lines >= PASTE_LINES || offset - *payload >= PASTE_BYTES {
                    tokens.push(Token {
                        span: *start..end,
                        label: paste_label(*lines),
                        kind: Kind::Fold,
                    });
                }
                open = None;
            } else {
                *lines += 1;
            }
        } else if let Some((marker, n, _)) = mark.filter(|(m, _, i)| *m != b'`' || !i.contains('`'))
        {
            open = Some((offset, end, marker, n, 0usize));
        } else {
            links(line, offset, &mut tokens, &mut image);
        }
        offset = end;
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn key(editor: &mut ComposerEdit, body: &mut String, code: KeyCode, mods: Mods) {
        assert!(editor.key(body, code, mods, 8));
    }

    #[test]
    fn editor_uses_graphemes_word_motion_and_terminal_cell_width() {
        let mut e = ComposerEdit::default();
        let mut body = String::new();
        e.insert(&mut body, "e\u{301}猫 dog");
        key(&mut e, &mut body, KeyCode::Left, Mods::CONTROL);
        assert_eq!(&body[e.cursor()..], "dog");
        key(&mut e, &mut body, KeyCode::Left, Mods::NONE);
        key(&mut e, &mut body, KeyCode::Backspace, Mods::NONE);
        assert_eq!(body, "e\u{301} dog");
        key(&mut e, &mut body, KeyCode::Backspace, Mods::NONE);
        assert_eq!(body, " dog");
        assert!(e.replace_body(&mut body, "A猫B\n👩‍💻x"));
        let view = e.view(&body, 3, 2);
        assert_eq!(view.lines, ["👩‍💻x", ""]);
        assert_eq!(view.caret, (0, 1));
        e.key(&mut body, KeyCode::Up, Mods::NONE, 3);
        assert_eq!(&body[e.cursor()..], "👩‍💻x");
        e.key(&mut body, KeyCode::Up, Mods::NONE, 3);
        assert_eq!(&body[e.cursor()..], "B\n👩‍💻x");
        assert!(e.view(&body, 0, 0).lines.is_empty());
    }

    #[test]
    // spec[verify compose.paste.long-fenced]
    fn folded_paste_uses_a_safe_fence_and_undo_and_delete_are_atomic() {
        let mut e = ComposerEdit::default();
        let mut body = String::from("left right");
        e.reset(&body);
        e.cursor = 4;
        let payload = format!("{}{}", "x\n".repeat(19), "````");
        assert!(e.paste(&mut body, &payload));
        assert!(body.starts_with("left\n`````text\n"));
        assert!(body.ends_with("\n`````\n right"));
        assert_eq!(e.view(&body, 80, 3).lines, ["left[pasted 20 lines] right"]);
        assert!(e.key(&mut body, KeyCode::Left, Mods::NONE, 80));
        assert_eq!(e.cursor(), 4);
        assert!(e.key(&mut body, KeyCode::Delete, Mods::NONE, 80));
        assert_eq!(body, "left right");
        key(&mut e, &mut body, KeyCode::Char('z'), Mods::CONTROL);
        let raw = body.clone();
        assert!(e.key(&mut body, KeyCode::Enter, Mods::NONE, 80));
        assert_eq!(body, raw);
        assert!(e.view(&body, 80, 40).lines.iter().any(|s| s == "`````text"));
        assert!(!e.key(&mut body, KeyCode::Enter, Mods::NONE, 80));
        key(&mut e, &mut body, KeyCode::Char('z'), Mods::CONTROL);
        assert_eq!(body, "left right");
        key(&mut e, &mut body, KeyCode::Char('y'), Mods::CONTROL);
        assert_eq!(body, raw);
    }

    #[test]
    fn byte_threshold_and_limit_are_exact_and_oversized_editor_results_keep_history() {
        let mut e = ComposerEdit::default();
        let mut body = String::new();
        e.paste(&mut body, &"x".repeat(1999));
        assert!(!body.starts_with('`'));
        assert!(e.replace_body(&mut body, ""));
        e.paste(&mut body, &"é".repeat(1000));
        assert!(body.starts_with("```text\n"));
        let raw = body.clone();
        assert!(!e.replace_body(&mut body, &"x".repeat(MAX_BODY_BYTES + 1)));
        assert!(!e.replace_body(&mut body, "untrusted\x1b[31m"));
        assert_eq!(body, raw);
        assert!(e.replace_body(&mut body, &"x".repeat(MAX_BODY_BYTES)));
        assert!(!e.insert(&mut body, "a"));
        assert!(!e.paste(&mut body, "猫"));
        key(&mut e, &mut body, KeyCode::Char('z'), Mods::CONTROL);
        assert_eq!(body, raw);
        for _ in 0..100 {
            e.insert(&mut body, "a");
        }
        assert!(e.undo.len() <= HISTORY_STEPS);
        assert!(e.undo.iter().map(Edit::weight).sum::<usize>() <= HISTORY_BYTES);
    }

    #[test]
    // spec[verify compose.chip.inline]
    // spec[verify compose.editor.round-trip]
    fn chips_roundtrip_canonical_markdown_and_never_consume_ordinary_links_or_code() {
        let mut body="![Screen](att:a1) [doc](att:a2) [title](vapor://trail/t) [web](https://example.org) `[literal](att:a8)`\n```md\n[code](att:a8)\n```".to_owned();
        let mut e = ComposerEdit::default();
        let original = body.clone();
        e.reset(&body);
        assert_eq!(e.tokens.len(), 3);
        let view = e.view(&body, 160, 8);
        assert_eq!(body, original);
        assert!(
            view.lines[0]
                .starts_with("[image 1] [doc] [@ title] [web](https://example.org) `[literal]")
        );
        let span = e.tokens[1].span.clone();
        assert!(e.remove_range(&mut body, span.start + 2..span.start + 3));
        assert!(!body.contains("(att:a2)"));
        key(&mut e, &mut body, KeyCode::Char('z'), Mods::CONTROL);
        assert!(body.contains("[doc](att:a2)"));
        key(&mut e, &mut body, KeyCode::Home, Mods::CONTROL);
        assert!(e.chip(&mut body, "[new]", "[new](att:a3)"));
        assert_eq!(e.cursor(), "[new](att:a3)".len());
        key(&mut e, &mut body, KeyCode::Backspace, Mods::NONE);
        assert!(body.starts_with("![Screen]"));
    }

    #[test]
    fn short_pasted_links_inside_existing_code_stay_literal_markdown() {
        for (source, at) in [("```md\n\n```", 6), ("before `code: ` after", 14)] {
            let mut e = ComposerEdit::default();
            let mut body = source.to_owned();
            e.reset(&body);
            e.cursor = at;
            assert!(e.paste(&mut body, "[literal](att:a1)"));
            assert!(e.tokens.is_empty());
            assert!(
                e.view(&body, 80, 4)
                    .lines
                    .iter()
                    .any(|s| s.contains("[literal](att:a1)"))
            );
        }
    }

    #[test]
    fn incremental_images_keep_document_order_across_insert_delete_undo_and_reopen() {
        let mut e = ComposerEdit::default();
        let mut body = String::new();
        e.paste(&mut body, "![first](att:a1) ");
        e.paste(&mut body, "![last](att:a3)");
        e.cursor = "![first](att:a1) ".len();
        e.paste(&mut body, "![middle](att:a2) ");
        let shown = "[image 1] [image 2] [image 3]";
        assert_eq!(e.view(&body, 80, 1).lines, [shown]);
        let mut reopened = ComposerEdit::default();
        reopened.reset(&body);
        assert_eq!(reopened.view(&body, 80, 1).lines, [shown]);
        e.cursor = 0;
        key(&mut e, &mut body, KeyCode::Delete, Mods::NONE);
        assert_eq!(e.view(&body, 80, 1).lines, [" [image 1] [image 2]"]);
        key(&mut e, &mut body, KeyCode::Char('z'), Mods::CONTROL);
        assert_eq!(e.view(&body, 80, 1).lines, [shown]);
    }
    #[test]
    fn combining_marks_at_chip_edges_never_move_the_cursor_inside_the_link() {
        let mut e = ComposerEdit::default();
        let mut body = String::new();
        e.chip(&mut body, "[a]", "[a](att:a)");
        e.insert(&mut body, "\u{301}");
        key(&mut e, &mut body, KeyCode::Left, Mods::NONE);
        assert_eq!(e.cursor(), "[a](att:a)".len());
        key(&mut e, &mut body, KeyCode::Left, Mods::NONE);
        assert_eq!(e.cursor(), 0);
    }

    #[test]
    fn warm_rows_match_cold_layout_after_edits_folds_resize_and_direct_draft_changes() {
        let mut e = ComposerEdit::default();
        let mut body = "猫👩‍💻x\n".repeat(180);
        e.reset(&body);
        for (width, code) in [
            (5, KeyCode::Left),
            (5, KeyCode::Up),
            (3, KeyCode::Up),
            (12, KeyCode::Home),
        ] {
            let expected = e.view(&body, width, 3);
            assert_eq!(e.view(&body, width, 3), expected);
            assert!(!e.rows.borrow().starts.is_empty());
            e.key(&mut body, code, Mods::NONE, width);
            e.insert(&mut body, "e\u{301}");
            let fresh = e.clone();
            fresh.rows.borrow_mut().starts.clear();
            assert_eq!(e.view(&body, width, 5), fresh.view(&body, width, 5));
        }
        e.key(&mut body, KeyCode::Home, Mods::CONTROL, 5);
        e.paste(&mut body, &"line\n".repeat(25));
        e.key(&mut body, KeyCode::Left, Mods::NONE, 5);
        assert!(e.key(&mut body, KeyCode::Enter, Mods::NONE, 5));
        e.key(&mut body, KeyCode::End, Mods::CONTROL, 5);
        let fresh = e.clone();
        fresh.rows.borrow_mut().starts.clear();
        assert_eq!(e.view(&body, 5, 3), fresh.view(&body, 5, 3));
        body = String::from("new");
        assert_eq!(
            e.view(&body, 5, 2),
            EditorView {
                lines: vec!["new".into()],
                source_offsets: vec![0],
                tones: vec![LineTone::Plain],
                caret: (3, 0)
            }
        );
    }

    #[test]
    fn logical_headings_and_fences_style_soft_wraps_and_recover_after_an_earlier_edit() {
        let mut e = ComposerEdit::default();
        let mut body = "# Heading\nfoo\n```rust\n## code\n```\nend".to_string();
        e.reset(&body);
        let view = e.view(&body, 5, 20);
        assert_eq!(
            view.lines,
            [
                "# Hea", "ding", "foo", "```ru", "st", "## co", "de", "```", "end"
            ]
        );
        assert_eq!(
            view.tones,
            [
                LineTone::Heading,
                LineTone::Heading,
                LineTone::Plain,
                LineTone::Code,
                LineTone::Code,
                LineTone::Code,
                LineTone::Code,
                LineTone::Code,
                LineTone::Plain
            ]
        );
        assert_eq!(view.source_offsets, [0, 5, 10, 14, 19, 22, 27, 30, 34]);
        e.remove_range(&mut body, 14..17);
        let view = e.view(&body, 5, 20);
        assert_eq!(view.tones[4], LineTone::Heading);
        assert_eq!(view.tones.last(), Some(&LineTone::Code));
    }

    #[test]
    fn vertical_motion_crosses_visual_rows_entirely_inside_a_wrapped_atomic_chip() {
        let mut e = ComposerEdit::default();
        let mut body = String::new();
        let markdown = "[long label](att:a)";
        e.chip(&mut body, "[long attachment label]", markdown);
        e.key(&mut body, KeyCode::Home, Mods::CONTROL, 4);
        e.key(&mut body, KeyCode::Down, Mods::NONE, 4);
        assert_eq!(e.cursor(), markdown.len());
        e.key(&mut body, KeyCode::Up, Mods::NONE, 4);
        assert_eq!(e.cursor(), 0);
    }
    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn arbitrary_edits_always_preserve_offsets_atoms_and_viewport(steps in prop::collection::vec((0u8..15,0usize..5),1..75),width in 1u16..12,height in 1u16..8){
            let mut e=ComposerEdit::default();
            let mut body=String::new();
            let chars=["e","\u{301}","猫","👩‍💻","\n"];
            for (action,n) in steps{
                match action{
                    0..=3=>{e.insert(&mut body,chars[n]);}
                    4=>{e.chip(&mut body,"[file]","[file](att:a)");}
                    5=>{e.key(&mut body,KeyCode::Left,Mods::NONE,width);}
                    6=>{e.key(&mut body,KeyCode::Right,Mods::NONE,width);}
                    7=>{e.key(&mut body,KeyCode::Left,Mods::CONTROL,width);}
                    8=>{e.key(&mut body,KeyCode::Backspace,Mods::NONE,width);}
                    9=>{e.key(&mut body,KeyCode::Delete,Mods::NONE,width);}
                    10=>{e.key(&mut body,KeyCode::Up,Mods::NONE,width);}
                    11=>{e.key(&mut body,KeyCode::Down,Mods::NONE,width);}
                    12=>{e.key(&mut body,KeyCode::Char('z'),Mods::CONTROL,width);}
                    13=>{e.key(&mut body,KeyCode::Char('y'),Mods::CONTROL,width);}
                    _=>{e.paste(&mut body,chars[n]);}
                }
                prop_assert!(body.is_char_boundary(e.cursor()));
                prop_assert!(e.tokens.iter().all(|t|t.span.start>=e.cursor()||t.span.end<=e.cursor()));
                let view=e.view(&body,width,height);
                prop_assert!(view.caret.0<width && view.caret.1<height);
                prop_assert!(view.lines.len()<=usize::from(height));
                prop_assert!(view.lines.iter().all(|line|line.width()<=usize::from(width)));
            }
        }
    }
}
