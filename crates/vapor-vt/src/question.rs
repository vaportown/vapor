#![allow(unexpected_cfgs)]
// Kani sets cfg(kani).
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The question at the bottom of the active screen. A footer is evidence of a
//! dialog, never authority to type. Only a complete, known control yields input.

use crate::rows::{indent, is_decorative, strip_box_frame, text_width};
use crate::{ProviderKind, claude_question, codex_screen, dialog};

pub(crate) const MAX_ROWS: usize = 80;
pub(crate) const MAX_BYTES: usize = 16_384;

#[derive(Clone, Eq, PartialEq)]
pub struct Question {
    /// Includes descriptions and navigation hints. No editor content.
    pub original: String,
    // A prompt can contain paragraphs. Keep the boundary before
    // appending labels, descriptions, and a write-in field.
    pub(crate) choices_at: Option<usize>,
    pub control: Control,
    pub kind: Kind,
    /// Known number of pending Codex questions, independent of the cursor.
    pub pending: Option<u32>,
    /// Only a live frame can distinguish a selected row from a paste.
    pub drawn_choice: bool,
    pub submit: Submit,
    /// Identity excludes the pointer but includes the whole visible list.
    pub body: String,
    // Compare the hidden rows locally on every observation. They must never
    // appear in the form, its labels, model input, logs, or an echo.
    pub(crate) private: Vec<String>,
}

impl Question {
    /// A complete prompt whose answer belongs in the client's own panel.
    pub(crate) fn preview(kind: Kind, original: String, body: String) -> Self {
        Self {
            original,
            choices_at: None,
            body,
            kind,
            control: Control::Preview,
            pending: None,
            drawn_choice: false,
            submit: Submit::Enter,
            private: Vec::new(),
        }
    }

    /// The public prompt above the first visible option.
    #[must_use]
    pub fn choice_prompt(&self) -> Option<&str> {
        self.original.get(..self.choices_at?)
    }

    /// [queue.changed] The question number, independent of the page
    /// within a long prompt. Only a verified request has this counter.
    #[must_use]
    pub fn request_position(&self) -> Option<(usize, usize)> {
        if self.kind != Kind::Request {
            return None;
        }
        let header = if self.control == Control::Recover(Recovery::Expand) {
            self.private.first()?.trim_start()
        } else {
            self.body.lines().next()?
        };
        if let Some(page) = header.strip_prefix("page ") {
            fraction(page.split_once(" · Q")?.1)
        } else {
            fraction(header.strip_prefix("Question ")?.split_once(' ')?.0)
        }
    }

    /// [queue.unsure] Keep the editor boundary through a resize, even
    /// if the available space will only fit a prompt and a hint.
    #[must_use]
    pub fn freeform_editor(&self) -> bool {
        self.kind == Kind::Async
            && (matches!(
                self.control,
                Control::Text | Control::Recover(Recovery::ClearLine)
            ) || (self.control == Control::Recover(Recovery::Expand)
                && self.body.lines().next() == Some("Type your answer"))
                || (self.control == Control::Preview && self.body.is_empty()))
    }

    /// An arrow to a private write-in would select a draft the person
    /// cannot see in Needs you.
    #[must_use]
    pub fn has_hidden_draft(&self) -> bool {
        !self.private.is_empty() && matches!(self.control, Control::Window { .. })
    }

    /// [queue.changed] When the pointer leaves a long draft, Codex
    /// replaces it with a label. Accept only its exact abbreviation
    /// while moving to a named choice. Never edit or send that label.
    #[must_use]
    pub fn same_write_in(&self, before: &Self) -> bool {
        use unicode_segmentation::UnicodeSegmentation;

        if self.private == before.private {
            return true;
        }
        let editing = |q: &Self| {
            matches!(&q.control, Control::Draft { labels, selected, .. }
            if *selected == labels.len() + 1)
        };
        if !editing(before) || editing(self) {
            return false;
        }
        // A long word can move below its number on leaving the
        // editor. Keep its hard breaks out of the grapheme count.
        let below = self
            .private
            .first()
            .is_some_and(|s| s.ends_with('.') && !s.contains(". "));
        let (Some(text), Some(shown)) = (before.private_lines(), self.private_lines()) else {
            return false;
        };
        let text = text.collect::<Vec<_>>();
        let shown = shown.collect::<Vec<_>>();
        if below && text == shown {
            return true;
        }
        let separator = if below { "" } else { " " };
        let text = text.join(separator);
        let shown = shown.join(separator);
        // Codex's other_label takes at most 512 bytes, then abbreviates
        // beyond 128 graphemes. Count a combined character as one.
        let text = &text[..text.floor_char_boundary(512)];
        let mut parts = text.grapheme_indices(true);
        let Some((end, _)) = parts.nth(125) else {
            return false;
        };
        parts.nth(2).is_some() && shown.strip_suffix("...") == Some(&text[..end])
    }

    fn private_lines(&self) -> Option<impl Iterator<Item = &str>> {
        let (first, rest) = self.private.split_first()?;
        let (_, text) = first.split_once('.')?;
        let text = text.strip_prefix(' ').unwrap_or(text);
        Some(
            std::iter::once(text).filter(|s| !s.is_empty()).chain(
                rest.iter()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.trim_start()),
            ),
        )
    }

    /// [queue.changed] A narrow view can stand for the expanded
    /// question while the person edits. Neither view authorizes a key
    /// in the other. Check each against its own exact draw before use.
    #[must_use]
    pub fn expands_write_in(&self, narrow: &Self) -> bool {
        let (Some(mut text), Some(lines)) = (self.write_in(), narrow.private_lines()) else {
            return false;
        };
        // Only the wide editor supplies the text. Each break in the
        // pane can stand for one space or split a word in two.
        for line in lines {
            let Some(rest) = text.strip_prefix(line) else {
                return false;
            };
            text = rest.strip_prefix(' ').unwrap_or(rest);
        }
        text.is_empty()
            && narrow.wrapped_write_in()
            && self.pending == narrow.pending
            && self.submit == narrow.submit
            && same_wrapped_body(&self.body, &narrow.body)
    }

    #[must_use]
    pub fn wrapped_write_in(&self) -> bool {
        matches!(&self.control, Control::Draft { labels, selected, .. }
            if *selected == labels.len() + 1)
            && self.private.iter().skip(1).any(|s| !s.trim().is_empty())
    }

    /// [queue.person-answers] Only the active editor shows the person's
    /// words verbatim. A label on an unselected row can be a summary.
    #[must_use]
    pub fn write_in(&self) -> Option<&str> {
        let Control::Draft { editable: true, .. } = self.control else {
            return None;
        };
        self.private.first()?.split_once(". ").map(|(_, text)| text)
    }

    /// [queue.changed] After Ctrl+U, require the empty editor on the
    /// same question. A literal "Other" in the editor is not its hint.
    #[must_use]
    pub fn cleared_write_in(
        &self,
        next: &Self,
        screen: &crate::VtScreen,
        lines: &[String],
    ) -> bool {
        let (
            Control::Draft {
                labels,
                editable: true,
                ..
            },
            Control::Choices {
                labels: choices,
                selected,
            },
        ) = (&self.control, &next.control)
        else {
            return false;
        };
        let Some((hint, names)) = choices.split_last() else {
            return false;
        };
        if !next.drawn_choice
            || next.kind != self.kind
            || self.pending != next.pending
            || self.submit != next.submit
            || names != labels
            || *selected != choices.len()
            || !matches!(hint.as_str(), "Other" | "Other (write an answer)")
        {
            return false;
        }
        let (row, col) = screen.cursor();
        let prefix = format!("  › {selected}. ");
        if col != crate::rows::text_width(&prefix)
            || !lines
                .get(row)
                .is_some_and(|s| s.strip_prefix(&prefix) == Some(hint))
            || !screen.bold_pointer(row)
            || !screen.dim_from(row, col)
        {
            return false;
        }
        next.body
            .rsplit_once(&format!("\n{selected}. {hint}\n\n"))
            .is_some_and(|(before, after)| {
                self.body
                    .strip_prefix(before)
                    .and_then(|s| s.strip_prefix('\n'))
                    == Some(after)
            })
    }
}

// The footer spaces its shortcuts out. A different width can put
// a newline there, between words, or inside a word in either view.
fn same_wrapped_body(mut left: &str, mut right: &str) -> bool {
    fn gap<'a>(s: &mut &'a str) -> &'a str {
        let rest = s.trim_start();
        let space = &s[..s.len() - rest.len()];
        *s = rest;
        space
    }
    loop {
        let a = gap(&mut left);
        let b = gap(&mut right);
        if a.is_empty() != b.is_empty() && !a.contains('\n') && !b.contains('\n') {
            return false;
        }
        let Some(c) = left.chars().next() else {
            return right.is_empty();
        };
        let Some(rest) = right.strip_prefix(c) else {
            return false;
        };
        left = &left[c.len_utf8()..];
        right = rest;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Submit {
    Enter,
    ControlJ,
    F9,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Request,
    Async,
    Confirm,
    Claude,
    Antigravity,
    Queue,
}

#[derive(Clone, Eq, PartialEq)]
pub enum Control {
    Preview,
    Recover(Recovery),
    Reveal,
    /// The main prompt would receive the shortcut. Keep the queue
    /// visible until the person clears the editor.
    QueuedDraft,
    Text,
    /// Options are hidden above or below the pointer. Only the visible
    /// selection may be sent. Each scroll requires another observation.
    Window {
        selected: usize,
        total: usize,
    },
    Notes {
        selected: usize,
    },
    /// The labels exclude the write-in. The cursor may be one past them.
    Draft {
        labels: Vec<String>,
        selected: usize,
        editable: bool,
    },
    Choices {
        labels: Vec<String>,
        selected: usize,
    },
}

/// Each recovery action requires its own request and observed result.
/// None submits or accepts an answer.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Recovery {
    Expand,
    LeaveSearch,
    BackToChoices { target: usize },
    ClearLine,
}

/// Reserve room for margins, the choice number, and the rest of
/// the visible prompt. Codex shows at most six rows of the editor.
#[must_use]
pub fn echo_room(panel: &Question, (height, width): (usize, usize)) -> (usize, usize) {
    let cols = width.saturating_sub(10);
    // A draft hides its input row and the gap before the footer. Count
    // both before clearing, just as we will for the empty editor.
    let hidden = if matches!(panel.control, Control::Draft { .. }) {
        2
    } else {
        0
    };
    let rows = height
        .saturating_sub(panel.original.lines().count() + hidden)
        .saturating_add(1)
        .min(6);
    (rows, cols)
}

#[must_use]
pub fn echo_fits(text: &str, panel: &Question, size: (usize, usize)) -> bool {
    echo_fits_in(text, echo_room(panel, size))
}

/// [queue.changed] The editor and the daemon check the same limits
/// before handing a replacement to the wrapper.
#[must_use]
pub fn edit_problem(text: &str, room: (usize, usize)) -> Option<&'static str> {
    if !safe(text) {
        Some("Use one line of text.")
    } else if matches!(text, "Other" | "Other (write an answer)") {
        Some("This matches the Codex hint.")
    } else if text.contains("  ") {
        Some("Use single spaces between words.")
    } else if !echo_fits_in(text, room) {
        Some("Shorten your answer to fit the Codex editor.")
    } else {
        None
    }
}

// A long word can wrap without a space.
fn echo_fits_in(text: &str, (rows, cols): (usize, usize)) -> bool {
    use unicode_width::UnicodeWidthStr;
    if cols < 8 || text.chars().count() > 999 || text.contains("  ") {
        return false;
    }
    let mut used = 1;
    let mut left = cols;
    for word in text.split(' ') {
        let n = word.width();
        if n > left && left != cols {
            used += 1;
            left = cols;
        }
        if n > cols {
            return false;
        }
        left = left.saturating_sub(n + 1);
        if used > rows {
            return false;
        }
    }
    true
}

pub(crate) fn safe(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(super) fn position(number: &[u8]) -> Option<usize> {
    match number {
        [n @ b'1'..=b'9'] => Some(usize::from(n - b'0')),
        [t @ b'1'..=b'9', n @ b'0'..=b'9'] => Some(usize::from((t - b'0') * 10 + (n - b'0'))),
        _ => None,
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(5)]
fn question_position_is_nonzero_and_bounded() {
    let bytes: [u8; 3] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= bytes.len());
    if let Some(n) = position(&bytes[..len]) {
        assert!((1..=99).contains(&n));
        assert_eq!(len, if n < 10 { 1 } else { 2 });
        assert_eq!(n % 10, usize::from(bytes[len - 1] - b'0'));
        kani::cover!(n == 99, "accepted the last two-digit number");
    }
}

pub(super) fn option(line: &str) -> Option<(usize, &str)> {
    let (number, label) = line.split_once(". ")?;
    if label.trim().is_empty() {
        return None;
    }
    Some((position(number.as_bytes())?, label.trim()))
}

// Codex lines up the descriptions with its own final option. Only
// remove text in that column from buttons. The full form keeps both.
fn description_column(rows: &[String]) -> Option<usize> {
    let (number, label) = rows.iter().rev().find_map(|line| {
        let row = strip_box_frame(line);
        option(row.strip_prefix("› ").unwrap_or(row))
    })?;
    let right = label.strip_prefix("None of the above  ")?.trim_start();
    right
        .starts_with("Optionally,")
        .then(|| text_width(label) - text_width(right) + usize::from(number >= 10))
}

fn button_part(row: &str, column: Option<usize>) -> &str {
    if let Some(column) = column
        && let Some((label, description)) = row.split_once("  ")
        && text_width(row) == column + text_width(description.trim_start())
    {
        return label;
    }
    row
}

// In a narrower pane the entire gap may be replaced by a line break.
pub(crate) fn repeats_button(labels: &[String], label: &str) -> bool {
    labels
        .iter()
        .any(|old| old.split_whitespace().eq(label.split_whitespace()))
}

// [queue.unsure] Codex can put the final label entirely below its
// number. Require a complete indented tail. Its text stays private.
fn label_below_number(line: &str, tail: &[String]) -> Option<(usize, &'static str)> {
    let number = line.strip_prefix("    ")?.strip_suffix('.')?;
    let n = position(number.as_bytes())?;
    let indent = " ".repeat(line.len() + 1);
    if tail.first()?.trim().is_empty()
        || !tail
            .iter()
            .all(|row| row.is_empty() || row.starts_with(&indent) && option(row.trim()).is_none())
    {
        return None;
    }
    Some((n, ""))
}

fn remaining(time: &str) -> Option<u32> {
    let (minutes, seconds) = time.split_once("m ").unwrap_or(("0", time));
    let seconds = seconds.strip_suffix('s')?;
    if minutes.len() > 4
        || seconds.len() > 2
        || !minutes
            .bytes()
            .chain(seconds.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let sec = seconds.parse::<u32>().ok().filter(|&n| n < 60)?;
    Some(minutes.parse::<u32>().ok()? * 60 + sec)
}

fn async_position(line: &str) -> Option<(u32, u32)> {
    let (i, n) = line.split_once(" of ")?;
    let (i, n) = (i.parse::<u32>().ok()?, n.parse::<u32>().ok()?);
    (i > 0 && i <= n).then_some((i, n))
}

// A partial "2 of 3" is also a boundary, never permission to search
// past the active page. Only async_position can establish the count.
fn async_boundary(row: &str) -> bool {
    let mut words = row.trim_end_matches('…').split_whitespace();
    let number = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if !words.next().is_some_and(number) {
        return false;
    }
    match (words.next(), words.next(), words.next()) {
        (None, _, _) => true,
        (Some(word), None, _) => word.eq_ignore_ascii_case("o") || word.eq_ignore_ascii_case("of"),
        (Some(word), Some(n), None) => word.eq_ignore_ascii_case("of") && number(n),
        _ => false,
    }
}

// Codex prints modifier glyphs on macOS and key names on Linux.
// Match whole shortcuts in one notation. Preserve what the client
// actually drew in the form revision, including any changed keys.
const ASYNC_KEYS: [&str; 8] = [
    "enter submit ⌃] skip ⇧→ main prompt",
    "enter submit ⌃] skip ⇧→ main prompt ⇧← next question",
    "enter submit ⌃] skip ⇧→ prev question",
    "enter submit ⌃] skip ⇧→ prev question ⇧← next question",
    "enter submit ^] skip shift+→ main prompt",
    "enter submit ^] skip shift+→ main prompt shift+← next question",
    "enter submit ^] skip shift+→ prev question",
    "enter submit ^] skip shift+→ prev question shift+← next question",
];

fn async_hints(binding: &str) -> bool {
    ASYNC_KEYS.contains(&binding)
}

const REQUEST_ENDINGS: [&str; 7] = [
    "answer esc to interrupt",
    "answer f12 to interrupt",
    "answer ←/→ to navigate questions esc to interrupt",
    "all ⌃p / ⌃n change question esc to interrupt",
    "all ^p / ^n change question esc to interrupt",
    "all esc to interrupt",
    "all ←/→ to navigate questions esc to interrupt",
];

#[derive(Clone, Copy, PartialEq)]
enum WrappedHint {
    Queue(&'static str),
    Choices,
    Text,
    Notes,
}

fn key_letters<'a>(rows: &'a [&str]) -> impl Iterator<Item = char> + Clone + 'a {
    rows.iter()
        .flat_map(|s| s.chars())
        .filter(|c| !c.is_whitespace() && !matches!(c, '|' | '·'))
}

// Don't match just the last shortcut on a wrapped row. The preceding
// words may limit answers to the visible option or identify an editor.
fn preceding_hint(rows: &[&str]) -> bool {
    (0..rows.len()).rev().any(|i| {
        let mut keys = key_letters(&rows[i..]).map(|c| c.to_ascii_lowercase());
        match rows[i].as_bytes().first().map(u8::to_ascii_lowercase) {
            Some(b'o') => {
                if !keys.by_ref().take(6).eq("option".chars()) {
                    return false;
                }
                let tail = keys.skip_while(|c| c.is_ascii_digit() || *c == '/');
                tail.clone().next().is_none()
                    || tail.clone().eq("tabtoaddnotes".chars())
                    || tail.eq("taboresctoclearnotes".chars())
            }
            Some(b't') => {
                keys.clone().eq("tabtoaddnotes".chars()) || keys.eq("taboresctoclearnotes".chars())
            }
            _ => false,
        }
    })
}

// [queue.unsure] A terminal can break a word at the right edge. Match
// the entire shortcut row, longest first, so the editor hint cannot be
// mistaken for part of the question. Only the ordinary parser grants keys.
fn wrapped_hint(rows: &[&str]) -> Option<(usize, WrappedHint)> {
    for start in 0..rows.len().saturating_sub(1) {
        if !rows[start].starts_with(['t', 'e']) || rows[start..].contains(&"") {
            continue;
        }
        let hints = key_letters(&rows[start..]);
        let matches = |prefix: &str, suffix: &str| {
            hints.clone().eq(prefix
                .chars()
                .chain(suffix.chars())
                .filter(|c| !c.is_whitespace()))
        };
        if let Some(keys) = ASYNC_KEYS.into_iter().find(|keys| matches(keys, "")) {
            return Some((start, WrappedHint::Queue(keys)));
        }
        if matches("tab or esc to clear notes", "enter to submit answer") {
            return Some((start, WrappedHint::Notes));
        }
        for suffix in REQUEST_ENDINGS {
            if matches("tab to add notes enter to submit", suffix) {
                return Some((start, WrappedHint::Choices));
            }
            if matches("enter to submit", suffix) {
                return Some((start, WrappedHint::Text));
            }
        }
    }
    None
}

// Match the final control cluster. A later editor, search, or status line ends it.
fn footer(rows: &[&str]) -> Option<(Kind, usize, bool)> {
    for start in (rows.len().saturating_sub(5)..rows.len()).rev() {
        let text = rows[start..].join(" ");
        let parts = text
            .split_whitespace()
            .filter(|s| !matches!(*s, "|" | "·"))
            .collect::<Vec<_>>()
            .join(" ");
        match parts.as_str() {
            "Press enter to confirm or esc to go back" => {
                return Some((Kind::Confirm, start, true));
            }
            _ if (parts.contains(" submit ⌃] skip") || parts.contains(" submit ^] skip"))
                && (parts.ends_with("main prompt")
                    || parts.ends_with("next question")
                    || parts.ends_with("prev question")
                    || parts.ends_with("skip")) =>
            {
                let (key, _) = parts.split_once(" submit ")?;
                if key.split_whitespace().count() == 1 {
                    let known = async_hints(&parts)
                        || matches!(
                            parts.as_str(),
                            "enter submit ⌃] skip" | "enter submit ^] skip"
                        );
                    return Some((Kind::Async, start, known));
                }
            }
            _ if short_request(&parts).is_some() => {
                return Some((Kind::Request, start, false));
            }
            _ if (parts.contains(" to submit answer") || parts.contains(" to submit all"))
                && (parts.ends_with(" to interrupt") || parts.ends_with("to submit answer")) =>
            {
                if preceding_hint(&rows[..start]) {
                    continue;
                }
                let (before, after) = parts.split_once(" to submit ")?;
                if after != "answer" && !after.ends_with(" to interrupt") {
                    continue;
                }
                let known = matches!(before, "enter" | "tab to add notes enter")
                    && REQUEST_ENDINGS.contains(&after);
                if !after.contains("interrupt")
                    && rows
                        .get(start + 1)
                        .is_some_and(|s| s.ends_with("interrupt"))
                {
                    continue;
                }
                return Some((Kind::Request, start, known));
            }
            _ => {}
        }
    }
    None
}

fn fraction(text: &str) -> Option<(usize, usize)> {
    let (i, n) = text.split_once('/')?;
    let i = position(i.as_bytes())?;
    let n = position(n.as_bytes())?;
    (i <= n).then_some((i, n))
}

// Scrolling leaves very little room for the shortcuts below a menu
// or its notes editor. A partial footer can only request a resize.
fn short_request(binding: &str) -> Option<usize> {
    let (counter, hint) = binding.strip_prefix("option ")?.split_once(' ')?;
    let (selected, total) = fraction(counter)?;
    (total <= 32
        && matches!(
            hint,
            "tab to add notes enter to submit answer"
                | "tab or esc to clear notes"
                | "tab or esc to clear notes enter to submit answer"
        ))
    .then_some(selected)
}

// [queue.unsure] Short panes split the prompt itself across pages
// or scroll the options above a notes editor. Only request a resize.
fn request_fragment(
    rows: &[String],
    stop: usize,
    screen: Option<&crate::VtScreen>,
    top: usize,
    selected: Option<usize>,
) -> Option<Question> {
    let header = rows.first()?.strip_prefix("  ")?;
    let page = if let Some(compact) = header.strip_prefix("page ") {
        let (page, question) = compact.split_once(" · Q")?;
        fraction(question)?;
        // A windowed menu can put its option counter on a separate row.
        if !rows[..stop].iter().rev().take(2).any(|s| {
            matches!(
                s.as_str(),
                "  ⌥pgup/⌥pgdn to page" | "  alt+pgup/alt+pgdn to page"
            )
        }) {
            return None;
        }
        Some(page)
    } else if let Some((counter, page)) = header.split_once(" · page ") {
        if !dialog::numbered_question(&[counter]) {
            return None;
        }
        Some(
            page.strip_suffix(" (⌥pgup/⌥pgdn)")
                .or_else(|| page.strip_suffix(" (alt+pgup/alt+pgdn)"))?,
        )
    } else if selected.is_some() && dialog::numbered_question(&[header]) {
        None
    } else {
        return None;
    };
    let first = match page {
        Some(s) => {
            let (at, total) = fraction(s)?;
            if total < 2 {
                return None;
            }
            at == 1
        }
        None => true,
    };
    if !rows[..stop].iter().any(|row| {
        let Some(text) = row.strip_prefix("  › ") else {
            return false;
        };
        if let Some(selected) = selected {
            option(text).is_some_and(|(n, _)| n == selected)
        } else {
            option(text).is_some() || text == "Type your answer (optional)"
        }
    }) || screen.is_some_and(|s| top >= s.rows() || !s.dim_from(top, 0))
    {
        return None;
    }
    // A later page may start with a continuation. Only the first line
    // beneath the client's dim page counter can name the question.
    let title = rows
        .get(1)
        .filter(|line| first && prompt_line(line) && !line.trim().is_empty() && screen.is_some());
    Some(Question {
        kind: Kind::Request,
        original: title
            .map_or("Codex needs more room to show this question.", |s| s.trim())
            .into(),
        ..request_space(rows.to_vec())
    })
}

// A position printed by Codex is evidence about the pointed row alone.
fn window(kind: Kind, footer: &str) -> Option<(usize, usize)> {
    let (prefix, rest) = footer.split_once("option ")?;
    let (position_text, suffix) = rest.split_once(' ')?;
    let (index, count) = fraction(position_text)?;
    if count > 32 {
        return None;
    }
    match kind {
        Kind::Request
            if prefix.is_empty()
                && suffix == "tab to add notes enter to submit answer esc to interrupt" => {}
        Kind::Async
            if matches!(
                (prefix, suffix),
                (
                    "enter submit ⌃] skip " | "f9 submit ⌃] skip ",
                    "⇧→ main prompt" | "⇧→ prev question" | "⇧← next question"
                ) | (
                    "enter submit ^] skip " | "f9 submit ^] skip ",
                    "shift+→ main prompt" | "shift+→ prev question" | "shift+← next question"
                )
            ) => {}
        _ => return None,
    }
    Some((index, count))
}

const QUEUE: &str = "• Queued follow-up inputs";

// [queue.changed] Stop even at a clipped counter. Falling through it
// would pair a question in history with the controls on the screen.
// Paths and fractions followed by words can belong to the prompt.
fn request_boundary(rows: &[String]) -> bool {
    let first = strip_box_frame(&rows[0]);
    let title = "Question";
    let numbers = if let Some(rest) = first.strip_prefix("Question ") {
        rest
    } else if !first.is_empty()
        && let Some(ending) = title.strip_prefix(first)
        && let Some(next) = rows.get(1)
        && let Some(rest) = strip_box_frame(next).strip_prefix(ending)
    {
        rest
    } else {
        return false;
    };
    let numbers = numbers.trim_start().trim_end_matches('…').trim_end();
    let Some((page, rest)) = numbers.split_once('/') else {
        return !numbers.is_empty() && numbers.bytes().all(|b| b.is_ascii_digit());
    };
    if rest
        .split_once('(')
        .is_some_and(|(_, count)| count.contains("unanswered"))
    {
        return true;
    }
    if page.is_empty() || !page.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let digit = |c: char| c.is_ascii_digit();
    let tail = rest.trim_start_matches(digit).trim_start();
    tail.is_empty()
        || tail.strip_prefix('(').is_some_and(|s| {
            let count = s.trim_start();
            count.starts_with(digit) || "unanswered)".starts_with(count)
        })
}

struct RequestHeader {
    rows: usize,
    text: String,
    active: bool,
}

// [queue.unsure] The countdown belongs to the counter even when the
// separator starts the next line. A clock split across rows can name
// the prompt, but cannot authorize a key. Never use its text as a title.
fn request_header(rows: &[String]) -> Option<RequestHeader> {
    let mut header = String::new();
    for (i, line) in rows.iter().take(3).enumerate() {
        let row = strip_box_frame(line);
        if row.is_empty() || header.len() + row.len() > 80 {
            return None;
        }
        header.extend(row.chars().filter(|c| !c.is_whitespace()));
        let Some(end) = header.find(')') else {
            continue;
        };
        let (counter, suffix) = header.split_at(end + 1);
        let (page, total, left) = dialog::question_numbers(counter)?;
        let mut text = format!("Question {page}/{total} ({left} unanswered)");
        let mut active = true;
        if suffix.is_empty() {
            if rows[i + 1..]
                .iter()
                .map(|s| strip_box_frame(s))
                .find(|row| !row.is_empty())
                .is_some_and(|row| row.starts_with('·'))
            {
                continue;
            }
        } else {
            let Some(clock) = suffix.strip_prefix("·auto-resolvesin") else {
                if "·auto-resolvesin".starts_with(suffix) {
                    continue;
                }
                return None;
            };
            if !clock.ends_with('s') {
                continue;
            }
            let seconds = if i == 0 {
                remaining(row.split_once(" · auto-resolves in ")?.1)?
            } else {
                remaining(&clock.replace('m', "m "))?
            };
            active = i == 0 && seconds > 6;
            text.push_str(if seconds <= 6 {
                " · auto-resolving"
            } else {
                " · auto-resolves"
            });
        }
        return Some(RequestHeader {
            rows: i + 1,
            text,
            active,
        });
    }
    None
}

/// [queue.answer-once] Codex prints earlier answers above its active form.
/// They cannot confirm a paste or make its echo ambiguous. If the heading
/// has scrolled away, retain the entire bounded search. The caller still
/// has to restore the placeholder and compare the complete panel.
#[must_use]
pub fn echo_rows(kind: Kind, lines: &[String]) -> std::ops::Range<usize> {
    let first = lines.len().saturating_sub(MAX_ROWS);
    let start = (first..lines.len()).rfind(|&i| match kind {
        Kind::Async => lines[i].trim_end() == QUEUE,
        Kind::Request => request_boundary(&lines[i..]) && request_header(&lines[i..]).is_some(),
        _ => false,
    });
    start.unwrap_or(first)..lines.len()
}

pub(super) fn panel(provider: ProviderKind, lines: &[String]) -> Option<Question> {
    read_panel(provider, lines, None)
}

fn read_panel(
    provider: ProviderKind,
    lines: &[String],
    screen: Option<&crate::VtScreen>,
) -> Option<Question> {
    match provider {
        ProviderKind::ClaudeCode => claude_question::read(lines, screen.map(crate::VtScreen::cols)),
        ProviderKind::Codex => complete(lines, screen).or_else(|| clipped(lines)),
        ProviderKind::Antigravity => crate::antigravity_screen::question_panel(lines),
        ProviderKind::Grok => None,
    }
}

// [queue.unsure] Some layouts have no control row at all. The heading
// belongs to the parent view, outside the question widget. A queue may
// also contain messages or an ordinary composer. Never copy the fragment.
fn clipped(lines: &[String]) -> Option<Question> {
    let end = lines.iter().rposition(|s| !s.trim().is_empty())? + 1;
    let lines = &lines[end.saturating_sub(MAX_ROWS)..end];
    let last = lines.last()?.trim();
    let warning = last == "Scroll to read the entire option"
        && lines
            .iter()
            .rev()
            .take(8)
            .any(|s| s.trim().strip_prefix("› ").and_then(option).is_some());
    let narrow = matches!(last, "⌃]…" | "^]…") && lines.iter().rev().nth(1)?.trim() == "ente…";
    let region = if warning || narrow {
        let i = lines.iter().rposition(|s| s.trim().starts_with("› "))?;
        &lines[i..]
    } else {
        let head = lines.iter().rposition(|s| s.trim() == QUEUE)?;
        let [blank, first, ..] = &lines[head + 1..] else {
            return None;
        };
        if !blank.trim().is_empty() || !first.starts_with("  ") || first.trim().is_empty() {
            return None;
        }
        &lines[head + 2..]
    };
    expansion(region, narrow)
}

/// After a person reveals a known queue, a tall title can push even
/// the heading off the screen. The only possible action is a resize.
#[must_use]
pub fn after_reveal(lines: &[String]) -> Option<Question> {
    if codex_screen::split_side_panes(lines).is_some() {
        return None;
    }
    let last = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let region = &lines[last.saturating_sub(MAX_ROWS - 1)..=last];
    let first = region.iter().position(|s| !s.trim().is_empty())?;
    let region = &region[first..];
    if !region[0].starts_with("  ") {
        return None;
    }
    expansion(region, false)
}

fn expansion(region: &[String], narrow: bool) -> Option<Question> {
    if region.iter().map(String::len).sum::<usize>() > MAX_BYTES
        || region.iter().any(|line| {
            let row = line.trim();
            !safe(line)
                || row.starts_with(['↳', '?', '•'])
                || row.contains("to answer")
                || row.contains("for shortcuts")
                || row.contains("to interrupt")
                || row.contains("edit last queued")
                || row.contains("submit ")
                || (row.starts_with('›')
                    && !narrow
                    && row.strip_prefix("› ").and_then(option).is_none())
        })
    {
        return None;
    }
    Some(request_space(region.to_vec()))
}

fn request_space(private: Vec<String>) -> Question {
    Question {
        choices_at: None,
        original: "Request a larger view to separate the Codex question from the editor.".into(),
        control: Control::Recover(Recovery::Expand),
        kind: Kind::Async,
        pending: None,
        drawn_choice: false,
        submit: Submit::Enter,
        body: String::new(),
        private,
    }
}

// [queue.first] Codex renders Markdown lists with the same numbers
// as answers. Only a separate, final menu or empty editor can put
// a list in the prompt. Check its actual pointer or dim hint below.
fn after_examples(rows: &[String], kind: Kind) -> Option<usize> {
    let last = rows
        .iter()
        .rposition(|s| !s.trim().is_empty() && (kind == Kind::Async || !is_decorative(s)))?;
    let gap = rows[..last].iter().rposition(|s| s.trim().is_empty())?;
    let field = &rows[gap + 1..=last];
    if !(kind == Kind::Async && field.len() == 1 && field[0] == "  Type your answer") {
        let first = field[0]
            .strip_prefix("  › ")
            .or_else(|| field[0].strip_prefix("    "))?;
        // A numbered request can scroll. The window and sequence checks
        // below still require the selected ordinal to match the footer.
        let (number, _) = option(first)?;
        if (kind == Kind::Async && number != 1)
            || !field
                .iter()
                .any(|s| s.strip_prefix("  › ").and_then(option).is_some())
        {
            return None;
        }
    }
    has_examples(&rows[..gap], kind).then_some(gap + 1)
}

fn has_examples(rows: &[String], kind: Kind) -> bool {
    let mut example = false;
    for row in rows {
        if row.trim().is_empty() || prompt_line(row) {
            continue;
        }
        // The numbered request leaves Markdown indentation intact.
        if !(list_item(row) || kind == Kind::Request && option(row.trim_start()).is_some()) {
            return false;
        }
        example = true;
    }
    example && rows.first().is_some_and(|s| !s.trim().is_empty())
}

fn list_item(line: &str) -> bool {
    // A sublist is indented again. Keep the unselected answer
    // column out of the prompt, even if a redraw lost its pointer.
    let item = line.trim_start();
    line.starts_with("  ")
        && (item.starts_with("• ") || indent(line) != 4 && option(item).is_some())
}

fn complete(lines: &[String], screen: Option<&crate::VtScreen>) -> Option<Question> {
    // Avoid allocating on the frequent editor redraw path.
    if !lines
        .iter()
        .rev()
        .find(|s| !s.trim().is_empty() && !is_decorative(s))
        .is_some_and(|s| {
            let row = strip_box_frame(s);
            [
                "interrupt",
                "tab or esc to clear notes",
                "answer",
                "main prompt",
                "next question",
                "prev question",
                "skip",
                "go back",
            ]
            .iter()
            .any(|s| row.ends_with(s) || !row.is_empty() && s.ends_with(row))
        })
    {
        return None;
    }
    let bottom = lines
        .iter()
        .rposition(|s| !s.trim().is_empty() && !is_decorative(s))?
        + 1;
    let visible = &lines[bottom.saturating_sub(MAX_ROWS)..bottom];
    if visible.last()?.len() > MAX_BYTES {
        return None;
    }
    let tail = &visible[visible.len().saturating_sub(5)..];
    if tail.iter().any(|s| s.len() > 2048) {
        return None;
    }
    let end: Vec<_> = tail.iter().map(|s| strip_box_frame(s)).collect();
    let normal = footer(&end);
    let wrapped = match normal {
        // A suffix can look like a complete wrapped shortcut. Keep
        // the option number that scopes it, even on a row of its own.
        None | Some((_, _, false)) => {
            wrapped_hint(&end).filter(|(at, _)| !preceding_hint(&end[..*at]))
        }
        _ => None,
    };
    let (kind, index, known) = match wrapped {
        Some((i, WrappedHint::Queue(_))) => (Kind::Async, i, false),
        Some((i, _)) => (Kind::Request, i, false),
        None => normal?,
    };
    if end[index..].contains(&"") {
        return None;
    }
    let binding = end[index..]
        .iter()
        .flat_map(|s| s.split_whitespace())
        .filter(|s| *s != "|")
        .collect::<Vec<_>>()
        .join(" ");
    let window = window(kind, &binding);
    let notes_key =
        kind == Kind::Request && binding == "tab or esc to clear notes enter to submit answer";
    let focus = wrapped.map(|(_, focus)| focus);
    let notes = notes_key || focus == Some(WrappedHint::Notes);
    let submit = match (kind, binding.as_str()) {
        (
            Kind::Request,
            "⌃j to submit answer esc to interrupt" | "^j to submit answer esc to interrupt",
        ) => Submit::ControlJ,
        (Kind::Async, b) if window.is_some() && b.starts_with("f9 submit ") => Submit::F9,
        _ => Submit::Enter,
    };
    let stop = visible.len() - tail.len() + index;
    // Only use the recovered words to locate a page. Input checks below
    // still require the actual binding on the screen.
    let hints = match focus {
        Some(WrappedHint::Queue(keys)) => keys,
        _ => binding.as_str(),
    };
    let navigation = hints.contains("next question") || hints.contains("prev question");
    // [queue.changed] A new queue cuts off both kinds of Codex counter.
    let queue = visible[..stop].iter().rposition(|s| s.trim() == QUEUE);
    let floor = queue.map_or(0, |i| i + 1);
    let start = (floor..stop).rfind(|&i| {
        let row = strip_box_frame(&visible[i]);
        match kind {
            Kind::Request => {
                request_boundary(&visible[i..stop])
                    || row.starts_with("page ") && row.contains(" · Q")
            }
            // A single question has no counter. A status in an earlier
            // message must never widen the boundary into scrollback.
            Kind::Async => navigation && async_boundary(row),
            Kind::Confirm => row == "Submit with unanswered questions?",
            Kind::Claude | Kind::Antigravity | Kind::Queue => false,
        }
    });
    // A single remaining question loses its counter. If navigation is
    // visible but the counter is clipped, the total is unknown.
    let pending = match (kind, start) {
        (Kind::Async, Some(i)) => {
            let (page, total) = async_position(strip_box_frame(&visible[i]))?;
            if (page == 1 && hints.contains("prev question"))
                || (page > 1 && hints.contains("main prompt"))
                || (page == total && hints.contains("next question"))
            {
                return None;
            }
            Some(total)
        }
        (Kind::Async, None) if !navigation && hints.ends_with("main prompt") => Some(1),
        _ => None,
    };
    // With no options the freeform editor has no pointer. Never infer
    // its contents from the title. Only offer removal of one visible
    // line between a verified queue boundary and an exact submit hint.
    if kind == Kind::Async
        && known
        && async_hints(&binding)
        && pending.is_some()
        && let Some(head) = queue
        && let [empty, first, rest @ ..] = &visible[head + 1..stop]
        && empty.trim().is_empty()
        && !first.trim().is_empty()
        && let Some(last) = rest.iter().rposition(|s| !s.trim().is_empty())
        && last > 0
        && rest[last - 1].trim().is_empty()
        && rest[last].trim() != "Type your answer"
        && rest[last].starts_with("  ")
        && !rest[last].trim().starts_with("reverse-i-search:")
        && visible[head..].iter().map(String::len).sum::<usize>() <= MAX_BYTES
        && visible[head + 1..stop].iter().all(|s| {
            let row = s.trim();
            safe(s)
                && !row.starts_with(['›', '↳', '?', '•'])
                && option(row).is_none()
                && !row.contains("reverse-i-search:")
                && row != "Type your answer"
        })
    {
        return Some(Question {
            choices_at: None,
            original: "Codex has a draft answer. Clear the line before writing a new answer."
                .into(),
            control: Control::Recover(Recovery::ClearLine),
            kind,
            pending,
            drawn_choice: false,
            submit,
            body: binding,
            private: visible[head..].to_vec(),
        });
    }
    let listed = match (start, kind) {
        (Some(i), Kind::Async) => Some(i + 1),
        (None, Kind::Async) if !navigation => queue.and_then(|head| {
            (head + 2 < stop && visible[head + 1].trim().is_empty()).then_some(head + 2)
        }),
        _ => None,
    }
    .and_then(|i| after_examples(&visible[i..stop], kind).map(|field| i..i + field));
    let start = match (start, kind, &listed) {
        (Some(start), ..) => start,
        (None, Kind::Async, Some(title)) => title.start,
        (None, Kind::Async, None) => {
            // A single question has no counter. Without an enclosing queue
            // we know only the last paragraph belongs to this title.
            let last = visible[..stop].iter().rposition(|s| !s.trim().is_empty())?;
            let marker = visible[..=last].iter().rposition(|line| {
                let row = strip_box_frame(line);
                row.starts_with("› ") || row == "Type your answer" || option(row).is_some()
            })?;
            let group = visible[..marker]
                .iter()
                .rposition(|s| s.trim().is_empty())
                .map_or(0, |i| i + 1);
            let first = group
                + visible[group..=marker].iter().position(|line| {
                    let row = strip_box_frame(line);
                    row.starts_with("› ") || row == "Type your answer" || option(row).is_some()
                })?;
            let title_end = visible[..first]
                .iter()
                .rposition(|s| !s.trim().is_empty())?;
            let paragraph = visible[..title_end]
                .iter()
                .rposition(|s| s.trim().is_empty())
                .map_or(0, |i| i + 1);
            if !navigation
                && let Some(head) = queue
                && head + 2 < paragraph
                && visible[head + 1].trim().is_empty()
                && !visible[head + 2].trim().is_empty()
                && visible[head + 2..=title_end]
                    .iter()
                    .all(|line| line.trim().is_empty() || prompt_line(line))
            {
                head + 2
            } else {
                paragraph
            }
        }
        _ => return None,
    };
    if start < floor {
        return None;
    }
    let region = &visible[start..];
    if region.iter().map(String::len).sum::<usize>() > MAX_BYTES || region.iter().any(|s| !safe(s))
    {
        return None;
    }
    if kind == Kind::Request {
        let short = short_request(&binding);
        if short.is_some()
            && binding.contains("clear notes")
            && !region[..stop - start]
                .iter()
                .any(|row| row == "  › Add notes")
        {
            return None;
        }
        if (known || notes_key || window.is_some() || short.is_some())
            && let Some(panel) =
                request_fragment(region, stop - start, screen, bottom - region.len(), short)
        {
            return Some(panel);
        }
    }
    let header = strip_box_frame(region.first()?);
    // A pointed line can be the person's editor, even when its text
    // looks like a numbered option. In an editor require the client's
    // empty placeholder at the end, with no continuation below it.
    let editor = kind == Kind::Request
        && !binding.contains("tab to add notes ")
        && focus != Some(WrappedHint::Choices);
    // [queue.unsure] A numbered draft followed by "tab to add notes"
    // can imitate a menu. Its continuation sits under the editor text.
    // The client's own shortcut begins at the counter's left margin.
    let margin = |s: &str| s.find(strip_box_frame(s));
    if kind == Kind::Request {
        let left = margin(&region[0]);
        if margin(&visible[stop]) != left {
            return None;
        }
        // A paste can also include a counter. Check the real submit
        // shortcut when it starts a new row after the notes hint.
        for i in index + 1..end.len() {
            if margin(&tail[i]) < left {
                let prefix: String = key_letters(&end[index..i]).collect();
                if prefix.ends_with("tabtoaddnotes") || prefix.ends_with("taboresctoclearnotes") {
                    return None;
                }
            }
        }
    }
    let content = &region[..stop - start];
    // Bind the placeholder to this one row. A paste may include the
    // words of either placeholder, even at both ends of the draft.
    let placeholder = if editor {
        let last = content
            .iter()
            .rposition(|s| !s.trim().is_empty() && !is_decorative(s))?;
        let empty = if notes {
            "› Add notes"
        } else {
            "› Type your answer (optional)"
        };
        // Continuations are indented. An echo check may restore the
        // empty editor without its original left padding.
        if strip_box_frame(&content[last]) != empty || margin(&content[last]) > margin(&region[0]) {
            return None;
        }
        Some(last)
    } else {
        None
    };
    let request = if kind == Kind::Request {
        Some(request_header(content)?)
    } else {
        None
    };
    // [queue.first] Opening notes changes the footer, not where the
    // numbered menu begins. Locate the menu above the verified editor.
    // A standalone text field has no menu, even after a numbered list.
    let listed = if kind == Kind::Request {
        let field = match placeholder {
            Some(i) if !notes => has_examples(&content[..i], kind).then_some(i),
            _ => after_examples(&content[..placeholder.unwrap_or(content.len())], kind),
        };
        field.map(|i| start..start + i)
    } else {
        listed
    };
    let details = if kind == Kind::Request && !editor {
        description_column(content)
    } else {
        None
    };
    let mut labels: Vec<String> = Vec::new();
    let mut selected = None;
    let mut text = false;
    let mut valid = (known || notes_key || window.is_some() || submit != Submit::Enter)
        && request.as_ref().is_none_or(|header| header.active)
        && (kind != Kind::Async || !navigation || pending.is_some());
    let mut first = None;
    let mut original: Vec<&str> = Vec::new();
    let mut body = Vec::new();
    let mut has_prompt = false;
    let mut choices_at = None;
    let mut last_option: Option<usize> = None;
    let mut selected_row = None;
    let mut column = None;
    let mut ambiguous_rows = false;
    let mut sequence_valid = true;
    for (index, line) in content.iter().enumerate() {
        if let Some(header) = &request
            && index < header.rows
        {
            if index == 0 {
                original.push(header.text.as_str());
                body.push(header.text.as_str());
            }
            continue;
        }
        let row = strip_box_frame(line);
        // An async editor can wrap a draft after a line whose contents
        // happen to be the placeholder. Never export that continuation.
        if kind == Kind::Async && text && !row.is_empty() {
            return None;
        }
        // [queue.unsure] The final line of a pasted draft can also
        // equal the placeholder. Require its own paragraph so the
        // preceding line of the answer cannot become a title.
        if kind == Kind::Async
            && row == "Type your answer"
            && (index == 0 || !region[index - 1].trim().is_empty())
        {
            // Codex also omits the gap when a title fills the pane.
            // Request more space without copying the ambiguous text.
            if !known || index == 0 || content[index + 1..].iter().any(|s| !s.trim().is_empty()) {
                return None;
            }
            let mut clipped = expansion(content, false)?;
            clipped.body = format!("{row}\n{binding}");
            return Some(clipped);
        }
        let pointed = row.starts_with('›');
        let literal = row.strip_prefix('›').unwrap_or(row).trim_start();
        if literal.contains("reverse-i-search:") || literal.ends_with('…') {
            valid = false;
        }
        if placeholder == Some(index) {
            text = !notes;
            // A person can type the exact hint. Codex dims only the
            // empty one, after the pointer. Keep the question visible
            // without copying or submitting a possible draft.
            if let Some(screen) = screen {
                let row = bottom - visible.len() + start + index;
                let col = text_width(line.split_once('›')?.0) + 1;
                if row >= screen.rows() || !screen.dim_from(row, col) {
                    valid = false;
                    continue;
                }
            }
        } else if kind == Kind::Async && row == "Type your answer" {
            text = true;
        } else if listed
            .as_ref()
            .is_some_and(|title| title.contains(&(start + index)))
        {
            has_prompt |= !literal.is_empty();
        } else if let Some((n, label)) = option(literal).or_else(|| {
            if kind == Kind::Async && screen.is_some() && selected_row.is_some() && !pointed {
                label_below_number(line, &region[index + 1..stop - start])
            } else {
                None
            }
        }) {
            if editor && !notes && pointed {
                return None;
            }
            let start = *first.get_or_insert(n);
            if n != start + labels.len()
                || labels.len() >= 32
                || window.map_or(start != 1, |(_, total)| n > total)
            {
                sequence_valid = false;
                valid = false;
            }
            if pointed && selected.replace(n).is_some() {
                return None;
            }
            // A continuation can start with a number. Only count
            // options in the client's numbered column.
            let col = line.chars().take_while(|c| !c.is_ascii_digit()).count();
            if *column.get_or_insert(col) != col {
                ambiguous_rows = true;
                valid = false;
            }
            if labels.is_empty() {
                // Each row before the last contributes one newline.
                choices_at = original
                    .iter()
                    .rposition(|s| !s.is_empty())
                    .map(|last| last + original[..=last].iter().map(|s| s.len()).sum::<usize>());
            }
            if kind == Kind::Async {
                // Only a following option proves the preceding label
                // isn't a write-in field. Keep wrapped actions distinct.
                if !ambiguous_rows
                    && sequence_valid
                    && let Some(previous) = last_option
                    && let Some(label) = labels.last_mut()
                {
                    for part in &original[previous + 1..] {
                        if !part.is_empty() {
                            label.push(' ');
                            label.push_str(part);
                        }
                    }
                }
                if pointed {
                    selected_row = Some(index);
                }
            }
            last_option = Some(index);
            // The first nine labels start one cell before the tenth.
            let details = details.map(|col| col - usize::from(n >= 10));
            let mut action = button_part(label, details).to_owned();
            if kind == Kind::Request && !editor {
                // The two columns wrap independently. A continuation
                // of "1. " starts three cells beyond the number.
                let under = col + 3 + usize::from(n >= 10);
                for row in &content[index + 1..] {
                    if indent(row) != under || row.trim().is_empty() {
                        break;
                    }
                    action.push(' ');
                    action.push_str(button_part(strip_box_frame(row), details));
                }
            }
            labels.push(action);
        } else if pointed {
            // A partially typed answer belongs only to the person at the keyboard.
            return None;
        } else if !literal.is_empty()
            && labels.is_empty()
            && (index > 0
                || kind == Kind::Async && async_position(header).is_none()
                || kind == Kind::Confirm)
        {
            has_prompt = true;
        }
        body.push(literal);
        original.push(row);
    }
    if kind == Kind::Request
        && !editor
        && window.is_none()
        && labels.len() < 2
        && index + 1 < end.len()
    {
        return None;
    }
    if !has_prompt || (selected.is_none() && !text) {
        return None;
    }
    // [queue.unsure] Only the parsed pointer can certify a menu.
    // A bold submit key with an ordinary pointer can be a paste
    // before we ever saw the empty editor.
    let mut drawn_choice = false;
    if let (Some(screen), Some(row)) = (screen, selected_row) {
        let top = bottom - visible.len();
        drawn_choice = screen.bold_pointer(top + start + row);
        let submit_row = visible[stop..].iter().position(|s| !s.trim().is_empty())?;
        if !drawn_choice && (listed.is_some() || screen.bold_lead(top + stop + submit_row)) {
            return None;
        }
    }
    let mut private_rows = Vec::new();
    let mut recovery = None;
    // Codex renders a write-in draft in the final option, or a reverse
    // search right below it. It is never a suggested answer.
    if kind == Kind::Async
        && let Some(i) = last_option
        && (ambiguous_rows
            || region.iter().any(|s| s.contains("reverse-i-search:"))
            || (window.is_none_or(|(_, total)| first.is_some_and(|n| n + labels.len() > total))
                && (!labels
                    .last()
                    .is_some_and(|s| matches!(s.as_str(), "Other" | "Other (write an answer)"))
                    || original[i + 1..].iter().any(|s| !s.is_empty()))))
    {
        let focused = selected_row == Some(i);
        let search = region.iter().any(|s| s.contains("reverse-i-search:"));
        let private = if ambiguous_rows || search {
            selected_row.unwrap_or(i).min(i)
        } else {
            i
        };
        let draft = &content[private..];
        private_rows = draft.to_vec();
        if sequence_valid
            && !ambiguous_rows
            && pending.is_some()
            && (async_hints(&binding) || window.is_some() && submit == Submit::Enter)
            && let (Some(cursor), Some(first)) = (selected, first)
            && let Some(total) = first
                .checked_add(labels.len() - 1)
                .filter(|n| (2..=32).contains(n))
            && window.map_or(known && first == 1, |(index, n)| {
                index == cursor && n == total
            })
            && !original[..private]
                .iter()
                .any(|s| s.contains("reverse-i-search:") || s.ends_with('…'))
            && !matches!(
                labels.last().map(String::as_str),
                Some("Other" | "Other (write an answer)")
            )
        {
            if search
                && focused
                && draft.iter().filter(|s| !s.trim().is_empty()).count() == 2
                && draft.get(1).is_some_and(|s| {
                    s.trim().starts_with("reverse-i-search: ")
                        && s.trim()
                            .strip_suffix(" cancel")
                            .unwrap_or(s.trim())
                            .ends_with("enter accept · esc")
                })
            {
                recovery = Some(Control::Recover(Recovery::LeaveSearch));
            } else if search
                && focused
                && draft
                    .get(1)
                    .is_some_and(|s| s.trim().starts_with("reverse-i-search:"))
            {
                // A narrow pane can clip the cancel binding. Don't send
                // Escape unless Codex draws that binding in full.
                recovery = Some(Control::Recover(Recovery::Expand));
            } else if !search && drawn_choice && valid && !text && window.is_none() {
                // [queue.first] The last option belongs to the person.
                // Retain all complete named choices and compare the draft
                // locally, ignoring only the pointer that an arrow moves.
                // Ctrl+U clears only up to the cursor. Require the end of
                // one fully visible line, with no collapsed paste or image.
                let prefix = format!("  › {total}. ");
                let editable = focused
                    && draft.len() == 2
                    && draft[1].is_empty()
                    && draft[0]
                        .strip_prefix(&prefix)
                        .is_some_and(|s| s.trim() == s && !s.contains(['[', ']', '…']))
                    && screen.is_some_and(|s| {
                        let row = bottom - visible.len() + start + i;
                        let end = crate::rows::text_width(&draft[0]);
                        s.cursor() == (row, end)
                            && end < s.cols().saturating_sub(1)
                            && !s.dim_from(row, crate::rows::text_width(&prefix))
                    });
                if focused {
                    private_rows[0] = private_rows[0].replacen('›', " ", 1);
                }
                labels.pop();
                recovery = Some(Control::Draft {
                    labels: std::mem::take(&mut labels),
                    selected: cursor,
                    editable,
                });
            } else if !search
                && focused
                && cursor == total
                && (labels.len() >= 2 || window.is_some())
            {
                recovery = Some(Control::Recover(Recovery::BackToChoices {
                    target: cursor - 1,
                }));
            } else if !search && valid && !focused && cursor < total {
                // Moving away from Other preserves its draft. That row
                // stays hidden. Expose only the pointed named option.
                recovery = Some(Control::Window {
                    selected: cursor,
                    total,
                });
            }
        }
        original.truncate(private);
        body.truncate(private);
        valid = false;
    }
    let control = if let Some(control) = recovery {
        control
    } else if !valid {
        Control::Preview
    } else if let Some((cursor, total)) = window {
        let ambiguous = kind == Kind::Async
            && first.is_some_and(|n| n + labels.len() <= total)
            && labels
                .last()
                .is_some_and(|s| matches!(s.as_str(), "Other" | "Other (write an answer)"));
        if selected == Some(cursor) && !text && !labels.is_empty() && !ambiguous {
            Control::Window {
                selected: cursor,
                total,
            }
        } else {
            Control::Preview
        }
    } else if notes {
        match selected {
            Some(selected) if placeholder.is_some() => Control::Notes { selected },
            _ => Control::Preview,
        }
    } else if text && labels.is_empty() {
        Control::Text
    } else if let Some(selected) = selected.filter(|_| !text && !labels.is_empty())
        && labels
            .iter()
            .enumerate()
            .all(|(i, label)| !repeats_button(&labels[..i], label))
    {
        Control::Choices { labels, selected }
    } else {
        Control::Preview
    };
    // Changing a key binding must also invalidate an in-flight step.
    body.extend_from_slice(&end[index..]);
    let body = body.join("\n");
    original.extend_from_slice(&end[index..]);
    Some(Question {
        choices_at,
        original: original.join("\n"),
        private: private_rows,
        kind,
        submit,
        body,
        control,
        pending,
        drawn_choice,
    })
}

/// [queue.unsure] Codex dims its hint. An ordinary or partly dim
/// placeholder can be the last paragraph of a paste, even with the
/// cursor on the footer between draws. Never publish that text.
#[must_use]
pub fn read_live_question(
    provider: ProviderKind,
    screen: &crate::VtScreen,
    lines: &[String],
) -> Option<Question> {
    let panel = read_inner(provider, lines, Some(screen))?;
    if panel.kind == Kind::Async && panel.body.lines().any(|row| row == "Type your answer") {
        let row = lines
            .iter()
            .rposition(|s| strip_box_frame(s) == "Type your answer")?;
        // A paste may end with newlines. Empty rows between the last
        // text and the footer are also part of the editable region.
        let footer = row + 1 + lines[row + 1..].iter().position(|s| !s.trim().is_empty())?;
        if row >= screen.rows() {
            return None;
        }
        if !screen.dim_from(row, 0) {
            // Do not disturb an active edit. With an unstyled frame
            // outside the editor, a resize can request a fresh draw.
            return (screen.cursor().0 >= footer && panel.control == Control::Text).then(|| {
                Question {
                    body: "Type your answer".into(),
                    ..request_space(vec![panel.original, panel.body])
                }
            });
        }
    }
    Some(panel)
}

/// Only a single, focused panel may receive keys. Pane dividers do not
/// identify the keyboard owner.
#[must_use]
pub fn read_question(provider: ProviderKind, lines: &[String]) -> Option<Question> {
    read_inner(provider, lines, None)
}

/// The queue can still open the editor when a preview is unavailable.
#[must_use]
pub fn queue_label(count: u32) -> String {
    if count == 1 {
        "1 question waiting in Codex".to_owned()
    } else {
        format!("{count} questions waiting in Codex")
    }
}

/// [queue.first] The part of an already public Codex form that fits a
/// summary. Keep the position, timeout, and controls on the full form.
#[must_use]
pub fn codex_prompt(text: &str) -> &str {
    let Some((first, rest)) = text.split_once('\n') else {
        return text;
    };
    let rest = rest.trim_start();
    if rest.is_empty() {
        return text;
    }
    if first
        .strip_suffix(" questions")
        .and_then(|s| s.parse::<u32>().ok())
        .is_some_and(|n| n > 1)
        && let Some(prompt) = rest.strip_prefix("• ")
    {
        return prompt;
    }
    if async_position(first).is_some() {
        return rest;
    }
    if first.starts_with("Question ") {
        // A narrow pane can split the counter in the middle of a word.
        let mut header = [""; 3];
        let mut rows = text;
        for i in 0..header.len() {
            let Some((line, tail)) = rows.split_once('\n') else {
                break;
            };
            header[i] = line
                .strip_suffix(" · auto-resolves")
                .or_else(|| line.strip_suffix(" · auto-resolving"))
                .unwrap_or(line);
            if header[i].ends_with(')') {
                if dialog::numbered_question(&header[..=i]) && !tail.trim_start().is_empty() {
                    return tail.trim_start();
                }
                break;
            }
            rows = tail;
        }
    }
    text
}

// [queue.first] Only a complete group immediately before the working
// row or queue can supply titles. Keep an empty body for a missing
// announcement. A conflicting one must replace even a same-size queue.
fn queued_panel(lines: &[String], count: u32) -> Question {
    let mut panel = Question {
        choices_at: None,
        original: queue_label(count),
        body: String::new(),
        private: Vec::new(),
        control: Control::Reveal,
        kind: Kind::Queue,
        pending: Some(count),
        drawn_choice: false,
        submit: Submit::Enter,
    };
    let rows = &lines[lines.len().saturating_sub(MAX_ROWS)..];
    let start = rows
        .iter()
        .rposition(|s| !s.trim().is_empty() && !s.starts_with("  ") && !s.starts_with("? "))
        .map_or(0, |i| i + 1);
    let Some(offset) = rows[start..].iter().position(|s| s.starts_with("? ")) else {
        return panel;
    };
    let first = start + offset;
    if let Some(titles) = queued_titles(rows, first, count) {
        // A wrap can split a word or fall between words. Check both
        // readings for secrets before showing the spaced one in Home.
        panel.original = titles.replace("\n  ", " ");
        panel.body = titles.replace("\n  ", "");
    } else {
        panel.body.clone_from(&panel.original);
    }
    panel
}

// An indented paragraph must not start another message, field or editor.
fn prompt_line(line: &str) -> bool {
    let row = line.trim();
    line.starts_with("  ")
        && !row.starts_with(['›', '↳', '?', '•'])
        && !row.contains("reverse-i-search:")
        && row != "Type your answer"
        && option(row).is_none()
        && async_position(row).is_none()
}

// Codex prints each question at the margin, followed by optional
// indented bullets. The bullets are not controls.
fn queued_titles(rows: &[String], first: usize, count: u32) -> Option<String> {
    // With no choices after a second paragraph, require the full gap
    // Codex leaves between the person's message and the question group.
    // Wrapped lines can stand between the message marker and the gap.
    // Never take any of their words for the question.
    let after_message = matches!(&rows[..first], [message @ .., a, b]
        if a.trim().is_empty() && b.trim().is_empty() && message.iter().rev()
            .find(|line| line.trim().is_empty() || !prompt_line(line))
            .is_some_and(|line| line.starts_with("› ")));
    let mut titles: Vec<String> = Vec::new();
    let mut blank = first == 0 || rows[first - 1].trim().is_empty();
    let mut options = false;
    let mut extra_paragraph = false;
    let mut bytes = 0;
    for row in &rows[first..] {
        bytes += row.len();
        if bytes > MAX_BYTES || !safe(row) {
            return None;
        }
        let row = row.trim_end();
        if row.is_empty() {
            blank = true;
            continue;
        }
        if let Some(title) = row.strip_prefix("? ") {
            if !blank || (extra_paragraph && !after_message) || title.starts_with(' ') {
                return None;
            }
            titles.push(title.to_owned());
            options = false;
            extra_paragraph = false;
        } else if row.starts_with("  • ") {
            if !blank && !options {
                return None;
            }
            options = true;
            extra_paragraph = false;
        } else if options && !blank {
            row.strip_prefix("    ")?;
        } else {
            // A list in the prompt can have another paragraph after
            // it. Only the full gap after a message can confirm that.
            if options && !after_message {
                return None;
            }
            options = false;
            // A separate example or code block can have its own
            // indentation. Never export it as a wrapped title.
            extra_paragraph |= blank;
            if !(prompt_line(row) || extra_paragraph && list_item(row)) {
                return None;
            }
            // Codex can print another paragraph before the choices.
            // Only the opening paragraph has the question marker. Leave
            // the rest for the editor with its own verified boundary.
            if !extra_paragraph {
                row.strip_prefix("  ").filter(|s| !s.starts_with(' '))?;
                let title = titles.last_mut()?;
                title.push('\n');
                title.push_str(row);
            }
        }
        blank = false;
    }
    if (extra_paragraph && !(after_message && blank)) || titles.len() != count as usize {
        return None;
    }
    match count {
        1 => titles.pop(),
        _ => Some(format!("{count} questions\n• {}", titles.join("\n• "))),
    }
}

fn read_inner(
    provider: ProviderKind,
    lines: &[String],
    screen: Option<&crate::VtScreen>,
) -> Option<Question> {
    if provider == ProviderKind::Codex {
        let queued = |rows: &[String]| {
            let (count, above, empty) = codex_screen::queued_input(rows, screen)?;
            let mut panel = queued_panel(above, count);
            if !empty {
                panel.control = Control::QueuedDraft;
            }
            Some(panel)
        };
        if let Some((left, right, _)) = codex_screen::split_side_panes(lines) {
            let read = |rows: &[String]| queued(rows).or_else(|| panel(provider, rows));
            let ((Some(mut q), None) | (None, Some(mut q))) = (read(&left), read(&right)) else {
                return None;
            };
            q.control = Control::Preview;
            if q.kind == Kind::Async {
                // [queue.unsure] The projected rows have lost the ink
                // and coordinates that identify a client's selection.
                // Even preview text goes to Home and the local reader.
                q.original =
                    "Codex has a question in a split view. Waiting for one active editor.".into();
                q.body.clear();
                q.choices_at = None;
                q.private.clear();
            }
            return Some(q);
        }
        if let Some(queue) = queued(lines) {
            return Some(queue);
        }
    }
    read_panel(provider, lines, screen)
}
