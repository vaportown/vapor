#![allow(unexpected_cfgs)]
// Kani sets cfg(kani).
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The question at the bottom of the active screen. A footer is evidence of a
//! dialog, never authority to type. Only a complete, known control yields input.

use crate::rows::{is_decorative, strip_box_frame, text_width};
use crate::{ProviderKind, claude_question, codex_screen, dialog};

mod native;
mod opencode;
pub use native::{Editor, Native};
pub(crate) use native::{editing, unwrapped};
pub use opencode::opencode_write_in;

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
        // Codex shows trailing blanks only with the insertion cursor
        // past them. An arrow or End can reveal or hide that margin.
        // This comparison is for navigation. Sending requires the
        // exact private row, including every visible trailing space.
        if let (Some(now), Some(was)) = (self.codex_candidate(), before.codex_candidate())
            && now.trim_end_matches(' ') == was.trim_end_matches(' ')
            && self.write_in().is_some() != before.write_in().is_some()
        {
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

    fn private_lines(&self) -> Option<impl Iterator<Item = &str> + Clone> {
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
        let (
            Control::Draft {
                labels, selected, ..
            },
            Control::Draft {
                labels: previous,
                selected: row,
                ..
            },
        ) = (&self.control, &narrow.control)
        else {
            return false;
        };
        if labels.len() != previous.len() || selected != row {
            return false;
        }
        let (Some(text), Some(lines)) = (self.codex_candidate(), narrow.private_lines()) else {
            return false;
        };
        let viewport = matches!(
            narrow.control,
            Control::Draft {
                editor: Editor::Viewport,
                ..
            }
        );
        native::matches_rows(text, lines, viewport)
            && (narrow.needs_draft_view() || self.private == narrow.private)
            && self.pending == narrow.pending
            && self.submit == narrow.submit
            && same_wrapped_body(&self.body, &narrow.body)
    }

    #[must_use]
    pub fn needs_draft_view(&self) -> bool {
        matches!(self.control, Control::Draft { editor, .. }
            if editor == Editor::Summary || self.private.iter().skip(1).any(|s| !s.trim().is_empty()))
    }

    /// [queue.changed] Codex scrolls longer answers. A saved
    /// preview gives no upper bound on the words that follow it.
    /// Give those and longer edits room for 999 double-width letters.
    #[must_use]
    pub fn long_write_in(&self) -> bool {
        self.needs_draft_view()
            && (matches!(
                self.control,
                Control::Draft {
                    editor: Editor::Viewport,
                    ..
                }
            ) || self.private.iter().any(|row| row.ends_with("..."))
                || self
                    .private
                    .iter()
                    .map(|row| text_width(row) + 1)
                    .sum::<usize>()
                    > 190)
    }

    /// [queue.person-answers] Only the active editor shows the person's
    /// words verbatim. A label on an unselected row can be a summary.
    #[must_use]
    pub fn write_in(&self) -> Option<&str> {
        if let Control::Native(field) = &self.control {
            return self.private.first().map(String::as_str).filter(|s| {
                !s.is_empty()
                    && matches!(
                        field.editor,
                        Editor::Writing { .. }
                            | Editor::Saved
                            | Editor::Unchecked { clipped: false }
                    )
            });
        }
        let Control::Draft {
            editor: Editor::Writing { end: true },
            ..
        } = self.control
        else {
            return None;
        };
        self.codex_candidate()
    }

    fn codex_candidate(&self) -> Option<&str> {
        let Control::Draft {
            editor: Editor::Saved | Editor::Summary | Editor::Writing { .. },
            ..
        } = self.control
        else {
            return None;
        };
        self.private.first()?.split_once(". ").map(|(_, text)| text)
    }

    /// [queue.person-answers] Check eligibility for reopening Codex's
    /// editor without treating the text in a saved row as an answer.
    /// Only write_in supplies the copy after the cursor is at the end.
    #[must_use]
    pub fn can_resume(&self, allowed: impl FnOnce(&str) -> bool) -> bool {
        self.codex_candidate().is_some_and(allowed)
    }

    /// A collapsed Grok row can quote only a prefix. It is never
    /// itself a draft or a paste acknowledgment.
    #[must_use]
    pub fn expands_summary(&self, full: &Self) -> bool {
        matches!(&self.control, Control::Native(field) if field.editor == Editor::Summary)
            && self.kind == Kind::Grok
            && self.body == full.body
            && self
                .private
                .first()
                .and_then(|s| s.strip_suffix('…'))
                .is_some_and(|start| full.write_in().is_some_and(|s| s.starts_with(start)))
    }

    /// [queue.changed] An unfocused “Other” may be a saved answer
    /// that happens to match the hint. Only Codex's dim text at the
    /// insertion point proves that a paste will start an empty field.
    #[must_use]
    pub fn empty_write_in(&self, screen: &crate::VtScreen, lines: &[String]) -> bool {
        let Control::Choices { labels, selected } = &self.control else {
            return false;
        };
        let Some(hint) = labels.last() else {
            return false;
        };
        if self.kind != Kind::Async
            || *selected != labels.len()
            || !matches!(hint.as_str(), "Other" | "Other (write an answer)")
        {
            return false;
        }
        let (row, col) = screen.cursor();
        let prefix = format!("  › {selected}. ");
        col == text_width(&prefix)
            && lines
                .get(row)
                .is_some_and(|s| s.strip_prefix(&prefix) == Some(hint))
            && screen.bold_pointer(row)
            && screen.dim_from(row, col)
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
                editor: Editor::Writing { end: true },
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
        {
            return false;
        }
        if !next.empty_write_in(screen, lines) {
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
    Grok,
    Queue,
}

#[derive(Clone, Eq, PartialEq)]
pub enum Control {
    Preview,
    Native(Native),
    Recover(Recovery),
    Reveal,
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
        editor: Editor,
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
/// the visible prompt. Allow up to six rows for a replacement.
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
    } else if !echo_fits_in(text, room) {
        if text.contains("  ") {
            Some("Use single spaces between words.")
        } else {
            Some("Shorten your answer to fit the Codex editor.")
        }
    } else {
        None
    }
}

// A long word can wrap without a space.
fn echo_fits_in(text: &str, (rows, cols): (usize, usize)) -> bool {
    use unicode_width::UnicodeWidthStr;
    if cols < 8 || rows == 0 || text.chars().count() > 999 {
        return false;
    }
    // The echo must reproduce every space. A soft wrap can swallow
    // blanks at a margin. Only allow repeated spaces on one row.
    if text.contains("  ") {
        return text.width() <= cols;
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

/// [queue.unsure] An editor can replace a paste or an attachment
/// with a short label anywhere in the draft. Never send that label
/// to Home as the person's words.
#[must_use]
pub fn folded_answer(text: &str) -> bool {
    text.contains('[')
        && ["[Pasted ", "[Image", "[Attachment"]
            .iter()
            .any(|marker| crate::rows::contains_ci(text, marker))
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

fn async_total(line: &str) -> Option<u32> {
    let (i, n) = line.split_once(" of ")?;
    let (i, n) = (i.parse::<u32>().ok()?, n.parse::<u32>().ok()?);
    (i > 0 && i <= n).then_some(n)
}

fn async_hints(binding: &str) -> bool {
    matches!(
        binding,
        "enter submit ⌃] skip ⇧→ main prompt"
            | "enter submit ⌃] skip ⇧→ main prompt ⇧← next question"
            | "enter submit ⌃] skip ⇧→ prev question"
            | "enter submit ⌃] skip ⇧→ prev question ⇧← next question"
    )
}

/// [queue.show-all] Return the question above a complete set of identical
/// buttons. A description, continued label, or unfamiliar key row keeps
/// the full text. This only affects display, never panel recognition.
pub fn prompt_above_buttons<'a, 'b>(
    original: &'a str,
    labels: impl DoubleEndedIterator<Item = &'b str> + ExactSizeIterator,
) -> Option<&'a str> {
    let (body, keys) = original.trim_end().rsplit_once('\n')?;
    let (kind, _, true) = footer(&[keys])? else {
        return None;
    };
    match kind {
        Kind::Request => {}
        Kind::Async if async_hints(&keys.split_whitespace().collect::<Vec<_>>().join(" ")) => {}
        _ => return None,
    }
    let mut prompt = body.trim_end();
    let mut pointer = false;
    for (index, label) in labels.enumerate().rev() {
        let (above, mut row) = prompt.rsplit_once('\n')?;
        if let Some(pointed) = row.strip_prefix("› ") {
            if pointer {
                return None;
            }
            pointer = true;
            row = pointed;
        }
        if option(row)? != (index + 1, label) {
            return None;
        }
        prompt = above;
    }
    let prompt = prompt.trim_end();
    (pointer && !prompt.is_empty()).then_some(prompt)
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
            _ if parts.contains(" submit ⌃] skip")
                && (parts.ends_with("main prompt")
                    || parts.ends_with("next question")
                    || parts.ends_with("prev question")
                    || parts.ends_with("skip")) =>
            {
                let (key, rest) = parts.split_once(" submit ")?;
                if key.split_whitespace().count() == 1 {
                    return Some((
                        Kind::Async,
                        start,
                        key == "enter" && !rest.contains("option "),
                    ));
                }
            }
            _ if (parts.contains(" to submit answer") || parts.contains(" to submit all"))
                && (parts.ends_with(" to interrupt") || parts.ends_with("to submit answer")) =>
            {
                // An editor hint on the preceding line changes what can
                // receive a key. Do not match a suffix of a wrapped footer.
                if start > 0
                    && matches!(
                        rows[start - 1].trim_end_matches([' ', '|']),
                        "tab or esc to clear notes" | "tab to add notes"
                    )
                {
                    continue;
                }
                let (before, after) = parts.split_once(" to submit ")?;
                if !matches!(
                    after,
                    "answer"
                        | "answer esc to interrupt"
                        | "answer ←/→ to navigate questions esc to interrupt"
                        | "all ⌃p / ⌃n change question esc to interrupt"
                        | "all esc to interrupt"
                        | "all ←/→ to navigate questions esc to interrupt"
                ) && !after.ends_with(" to interrupt")
                {
                    continue;
                }
                let known = matches!(before, "enter" | "tab to add notes enter")
                    && matches!(
                        after,
                        "answer esc to interrupt"
                            | "answer f12 to interrupt"
                            | "answer ←/→ to navigate questions esc to interrupt"
                            | "all ⌃p / ⌃n change question esc to interrupt"
                            | "all esc to interrupt"
                            | "all ←/→ to navigate questions esc to interrupt"
                    );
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

// A position printed by Codex is evidence about the pointed row alone.
fn window(kind: Kind, footer: &str) -> Option<(usize, usize)> {
    let (prefix, rest) = footer.split_once("option ")?;
    let (position_text, suffix) = rest.split_once(' ')?;
    let (index, count) = position_text.split_once('/')?;
    let index = position(index.as_bytes())?;
    let count = position(count.as_bytes())?;
    if index > count || count > 32 {
        return None;
    }
    match kind {
        Kind::Request
            if prefix.is_empty()
                && suffix == "tab to add notes enter to submit answer esc to interrupt" => {}
        Kind::Async
            if matches!(prefix, "enter submit ⌃] skip " | "f9 submit ⌃] skip ")
                && matches!(
                    suffix,
                    "⇧→ main prompt" | "⇧→ prev question" | "⇧← next question"
                ) => {}
        _ => return None,
    }
    Some((index, count))
}

const QUEUE: &str = "• Queued follow-up inputs";

pub(super) fn panel(provider: ProviderKind, lines: &[String]) -> Option<Question> {
    read_panel(provider, lines, None)
}

fn read_panel(
    provider: ProviderKind,
    lines: &[String],
    screen: Option<&crate::VtScreen>,
) -> Option<Question> {
    match provider {
        ProviderKind::ClaudeCode => claude_question::read(lines, screen),
        ProviderKind::Codex => complete(lines, screen).or_else(|| clipped(lines)),
        ProviderKind::Antigravity => crate::antigravity_screen::question_panel(lines, screen),
        ProviderKind::Grok => crate::grok_screen::question_panel(lines, screen),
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
    let narrow = last == "⌃]…" && lines.iter().rev().nth(1)?.trim() == "ente…";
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
                "answer",
                "main prompt",
                "next question",
                "prev question",
                "skip",
                "go back",
            ]
            .iter()
            .any(|s| row.ends_with(s))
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
    let (kind, index, known) = footer(&end)?;
    let binding = end[index..]
        .iter()
        .flat_map(|s| s.split_whitespace())
        .filter(|s| *s != "|")
        .collect::<Vec<_>>()
        .join(" ");
    let window = window(kind, &binding);
    let notes =
        kind == Kind::Request && binding == "tab or esc to clear notes enter to submit answer";
    let submit = match (kind, binding.as_str()) {
        (Kind::Request, "⌃j to submit answer esc to interrupt") => Submit::ControlJ,
        (Kind::Async, b) if window.is_some() && b.starts_with("f9 submit ") => Submit::F9,
        _ => Submit::Enter,
    };
    let stop = visible.len() - tail.len() + index;
    let navigation = binding.contains("next question") || binding.contains("prev question");
    let start = visible[..stop].iter().rposition(|line| {
        let row = strip_box_frame(line);
        match kind {
            Kind::Request => row.starts_with("Question ") && row.contains('/'),
            // A single question has no counter. A status in an earlier
            // message must never widen the boundary into scrollback.
            Kind::Async => navigation && async_total(row).is_some(),
            Kind::Confirm => row == "Submit with unanswered questions?",
            Kind::Claude | Kind::Antigravity | Kind::Grok | Kind::Queue => false,
        }
    });
    // A single remaining question loses its counter. If navigation is
    // visible but the counter is clipped, the total is unknown.
    let pending = match (kind, start) {
        (Kind::Async, Some(i)) => async_total(strip_box_frame(&visible[i])),
        (Kind::Async, None) if !navigation && binding.ends_with("main prompt") => Some(1),
        _ => None,
    };
    // With no options the freeform editor has no pointer. Never infer
    // its contents from the title. Only offer removal of one visible
    // line between a verified queue boundary and an exact submit hint.
    if kind == Kind::Async
        && known
        && async_hints(&binding)
        && let Some(head) = visible[..stop].iter().rposition(|s| s.trim() == QUEUE)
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
    let start = match (start, kind) {
        (Some(start), _) => start,
        (None, Kind::Async) => {
            // A single question has no counter. Its title starts below a blank row.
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
            visible[..title_end]
                .iter()
                .rposition(|s| s.trim().is_empty())
                .map_or(0, |i| i + 1)
        }
        _ => return None,
    };
    let region = &visible[start..];
    if region.iter().map(String::len).sum::<usize>() > MAX_BYTES || region.iter().any(|s| !safe(s))
    {
        return None;
    }
    let header = strip_box_frame(region.first()?);
    // A pointed line can be the person's editor, even when its text
    // looks like a numbered option. In an editor require the client's
    // empty placeholder at the end, with no continuation below it.
    let editor = kind == Kind::Request && !binding.contains("tab to add notes ");
    if editor {
        let last = region[..stop - start]
            .iter()
            .rev()
            .find(|s| !s.trim().is_empty() && !is_decorative(s))?;
        let empty = if notes {
            "› Add notes"
        } else {
            "› Type your answer (optional)"
        };
        if strip_box_frame(last) != empty {
            return None;
        }
    }
    let mut timer = None;
    if kind == Kind::Request {
        if let Some((counter, time)) = header.split_once(" · auto-resolves in ") {
            if !dialog::numbered_question(&[counter.to_owned()]) {
                return None;
            }
            timer = Some((counter, remaining(time)?));
        } else if !dialog::numbered_question(&region[..stop - start]) {
            return None;
        }
    }
    // A ticking clock must neither change the answer buttons every second
    // nor be taken as a receipt. Withdraw controls before automatic expiry.
    let timed = timer.map(|(counter, seconds)| {
        if seconds <= 6 {
            format!("{counter} · auto-resolving")
        } else {
            format!("{counter} · auto-resolves")
        }
    });
    let mut labels: Vec<String> = Vec::new();
    let mut selected = None;
    let mut text = false;
    let mut valid = (known || notes || window.is_some() || submit != Submit::Enter)
        && timer.is_none_or(|(_, seconds)| seconds > 6);
    let mut first = None;
    let mut notes_visible = false;
    let mut choices_at = None;
    let mut original: Vec<&str> = Vec::new();
    let mut body = Vec::new();
    let mut has_prompt = false;
    let mut last_option: Option<usize> = None;
    let mut selected_row = None;
    let mut column = None;
    let mut ambiguous_rows = false;
    let mut sequence_valid = true;
    for (index, line) in region[..stop - start].iter().enumerate() {
        let row = strip_box_frame(line);
        let row = if index == 0 {
            timed.as_deref().unwrap_or(row)
        } else {
            row
        };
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
            if !known
                || index == 0
                || region[index + 1..stop - start]
                    .iter()
                    .any(|s| !s.trim().is_empty())
            {
                return None;
            }
            let mut clipped = expansion(&region[..stop - start], false)?;
            clipped.body = format!("{row}\n{binding}");
            return Some(clipped);
        }
        let pointed = row.starts_with('›');
        let literal = row.strip_prefix('›').unwrap_or(row).trim_start();
        if literal.contains("reverse-i-search:") || literal.ends_with('…') {
            valid = false;
        }
        if (kind == Kind::Request && pointed && literal == "Type your answer (optional)")
            || (kind == Kind::Async && row == "Type your answer")
        {
            text = true;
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
            if first.is_none() {
                choices_at = original
                    .iter()
                    .rposition(|s| !s.is_empty())
                    .map(|i| original[..=i].iter().map(|s| s.len()).sum::<usize>() + i);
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
            if kind == Kind::Async {
                // A continuation indented farther than the actual option
                // column can itself begin with a number. Treat it as a draft.
                let col = line.chars().take_while(|c| !c.is_ascii_digit()).count();
                if *column.get_or_insert(col) != col {
                    ambiguous_rows = true;
                }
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
            labels.push(label.to_owned());
        } else if pointed && literal == "Add notes" && notes && !notes_visible {
            notes_visible = true;
        } else if pointed {
            // A partially typed answer belongs only to the person at the keyboard.
            return None;
        } else if !literal.is_empty()
            && labels.is_empty()
            && (index > 0
                || kind == Kind::Async && async_total(header).is_none()
                || kind == Kind::Confirm)
        {
            has_prompt = true;
        }
        body.push(literal);
        original.push(row);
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
        if !drawn_choice && screen.bold_lead(top + stop + submit_row) {
            return None;
        }
    }
    let mut private_rows = Vec::new();
    let mut recovery = None;
    // [queue.unsure] In the focused row Codex dims its own “Other”.
    // The same word in normal ink, with an insertion point on it, is
    // the person's edit. Never infer this from an unfocused label.
    let hint = labels
        .last()
        .is_some_and(|s| matches!(s.as_str(), "Other" | "Other (write an answer)"))
        && !screen.is_some_and(|s| {
            let Some(i) = selected_row.filter(|i| Some(*i) == last_option) else {
                return false;
            };
            let row = bottom - visible.len() + start + i;
            let (at, col) = s.cursor();
            let Some((prefix, _)) = region[i].split_once(". ") else {
                return false;
            };
            let first = text_width(prefix) + 2;
            s.cursor_shown()
                && drawn_choice
                && row == at
                // The visible row omits trailing spaces. The editor
                // checks the right margin before returning the text.
                && col >= first
                && !s.dim_from(row, first)
        });
    // Codex renders a write-in draft in the final option, or a reverse
    // search right below it. It is never a suggested answer.
    if kind == Kind::Async
        && let Some(i) = last_option
        && (ambiguous_rows
            || region.iter().any(|s| s.contains("reverse-i-search:"))
            || (window.is_none_or(|(_, total)| first.is_some_and(|n| n + labels.len() > total))
                && (!hint || original[i + 1..].iter().any(|s| !s.is_empty()))))
    {
        let focused = selected_row == Some(i);
        let search = region.iter().any(|s| s.contains("reverse-i-search:"));
        let private = if ambiguous_rows || search {
            selected_row.unwrap_or(i).min(i)
        } else {
            i
        };
        let draft = &region[private..stop - start];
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
            && !hint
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
            } else if !search && drawn_choice && !text && window.is_none() {
                // [queue.first] The names and keys were verified above.
                // An ellipsis in the private row cannot hide those names.
                // Retain all complete named choices and compare the draft
                // locally, ignoring only the pointer that an arrow moves.
                // Ctrl+U clears only up to the cursor. Require the end of
                // one fully visible line, with no collapsed paste or image.
                let prefix = if focused {
                    format!("  › {total}. ")
                } else {
                    format!("    {total}. ")
                };
                let mut editor = Editor::Menu;
                if draft.len() == 2
                    && draft[1].is_empty()
                    && let Some(text) = draft[0].strip_prefix(&prefix)
                    && !text.trim().is_empty()
                    && let Some(screen) = screen
                    // A saved label only requests a move back to the
                    // editor. Punctuation there needs the live caret
                    // before we can return a single word to Home.
                    && !folded_answer(text)
                    && (!focused || screen.cursor_shown()
                        || !(text.contains(['[', ']', '…']) || text.ends_with("...")))
                {
                    let row = bottom - visible.len() + start + i;
                    let start = text_width(&prefix);
                    let end = text_width(&draft[0]);
                    if end < screen.cols().saturating_sub(1) && !screen.dim_from(row, start) {
                        if focused {
                            editor = editing(
                                screen,
                                row,
                                start,
                                &[text],
                                &mut private_rows[0],
                                screen.cursor_shown(),
                            )
                            .unwrap_or(Editor::Menu);
                        } else if text.len() < 512 {
                            use unicode_segmentation::UnicodeSegmentation;
                            editor = match text.strip_suffix("...") {
                                Some(prefix) if prefix.graphemes(true).count() == 125 => {
                                    Editor::Summary
                                }
                                _ => Editor::Saved,
                            };
                        }
                    }
                }
                // [queue.changed] Codex keeps eight rows around the
                // cursor. Only a new draw can supply the complete line.
                if focused
                    && draft.len() == 9
                    && draft[8].is_empty()
                    && let Some(screen) = screen
                    && let Some(first) = draft[0].strip_prefix(&prefix)
                {
                    let row = bottom - visible.len() + start + i;
                    let column = text_width(&prefix);
                    let pad = " ".repeat(column);
                    if let Some(lines) = std::iter::once(Some(first))
                        .chain(draft[1..8].iter().map(|s| s.strip_prefix(&pad)))
                        .collect::<Option<Vec<_>>>()
                        && lines.iter().all(|s| !s.trim().is_empty())
                        && editing(
                            screen,
                            row,
                            column,
                            &lines,
                            &mut private_rows[7],
                            screen.cursor_shown(),
                        )
                        .is_some()
                    {
                        editor = Editor::Viewport;
                    }
                }
                if focused {
                    private_rows[0] = private_rows[0].replacen('›', " ", 1);
                }
                labels.pop();
                recovery = Some(Control::Draft {
                    labels: std::mem::take(&mut labels),
                    selected: cursor,
                    editor,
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
            Some(selected) if notes_visible && !text => Control::Notes { selected },
            _ => Control::Preview,
        }
    } else if text && labels.is_empty() {
        Control::Text
    } else if let Some(selected) = selected.filter(|_| !text && !labels.is_empty()) {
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

// Codex prints each question at the margin, followed by optional
// indented bullets. The bullets are not controls.
fn queued_titles(rows: &[String], first: usize, count: u32) -> Option<String> {
    let mut titles: Vec<String> = Vec::new();
    let mut blank = first == 0 || rows[first - 1].trim().is_empty();
    let mut options = false;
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
            if !blank || title.starts_with(' ') {
                return None;
            }
            titles.push(title.to_owned());
            options = false;
        } else if row.starts_with("  • ") {
            if !blank && !options {
                return None;
            }
            options = true;
        } else if blank {
            return None;
        } else if options {
            row.strip_prefix("    ")?;
        } else {
            row.strip_prefix("  ").filter(|s| !s.starts_with(' '))?;
            let title = titles.last_mut()?;
            title.push('\n');
            title.push_str(row);
        }
        blank = false;
    }
    if titles.len() != count as usize {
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
        if let Some((left, right, _)) = codex_screen::split_side_panes(lines) {
            let ((Some(mut q), None) | (None, Some(mut q))) =
                (panel(provider, &left), panel(provider, &right))
            else {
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
                q.private.clear();
            }
            return Some(q);
        }
        if let Some((count, above)) = codex_screen::queued_input(lines) {
            return Some(queued_panel(above, count));
        }
    }
    read_panel(provider, lines, screen)
}
