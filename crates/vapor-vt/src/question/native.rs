// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] A choice and a write-in can occupy the same
//! row. Keep the words out of every public description of the form.

use super::{Control, Kind, Question, Submit, repeats_button, safe};
use crate::{VtScreen, rows::text_width};

/// Where the client will put the next keystroke.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Editor {
    /// No visible write-in. The client may have kept an earlier edit.
    Menu,
    /// The row holds a draft. Return to the field before replacing it.
    Saved,
    /// Grok kept a write-in but the person unchecked it. Opening the
    /// editor would check it again and could remove a named answer.
    Unchecked { clipped: bool },
    /// The row is a shortened preview. Only opening it can give a full draft.
    Summary,
    /// The editor can scroll text out of view above or below the cursor.
    /// A private redraw is needed to know what is above or below it.
    Viewport,
    /// A cursor inside the write-in, with or without text.
    Writing { end: bool },
}

#[derive(Clone, Eq, PartialEq)]
pub struct Native {
    /// Number assigned to the first visible answer, even in a scrolled list.
    pub first: usize,
    /// Named options, excluding the write-in and any confirmation row.
    pub labels: Vec<String>,
    /// One-based. The write-in and confirmation follow the named rows.
    /// Zero when the client takes a direct number from anywhere on the list.
    pub selected: usize,
    /// Zero-based named options. None for a single choice.
    pub checks: Option<Vec<usize>>,
    pub editor: Editor,
}

impl Native {
    /// [queue.changed] Grok labels options in base 36 but accepts only
    /// the digits through f as shortcuts. g can move to the first row
    /// and later letters can type into the write-in.
    pub const GROK_SHORTCUTS: usize = 15;

    #[must_use]
    pub fn writing(&self) -> bool {
        matches!(self.editor, Editor::Writing { .. } | Editor::Viewport)
    }

    /// Never return a public field with an ambiguous option.
    pub(crate) fn panel(
        self,
        kind: Kind,
        prompt: &str,
        options: &str,
        identity: &str,
        text: String,
    ) -> Option<Question> {
        if !(1..=32).contains(&self.labels.len())
            || self.labels.iter().enumerate().any(|(i, label)| {
                label.trim().is_empty() || repeats_button(&self.labels[..i], label)
            })
            || !safe(&text)
        {
            return None;
        }
        Some(Question {
            original: format!("{prompt}\n\n{options}"),
            choices_at: Some(prompt.len()),
            control: Control::Native(self),
            kind,
            pending: None,
            drawn_choice: false,
            submit: Submit::Enter,
            body: format!("{identity}\n{prompt}\n{options}"),
            private: vec![text],
        })
    }
}

impl Question {
    /// [queue.show-all] Grok reserves a third of the screen for the
    /// menu and keeps at least three named options. A full first window
    /// can hide more options without a scroll marker. The estimate only
    /// requests a taller draw. Never infer an answer from a row count.
    #[must_use]
    pub fn may_scroll_options(&self, rows: usize) -> bool {
        let slots = (rows.saturating_mul(33) / 100).saturating_sub(5).max(3);
        self.kind == Kind::Grok
            && matches!(&self.control, Control::Native(field)
            if field.first > 1 || field.labels.len() >= slots)
    }

    /// [queue.show-all] Grok pins its answer field under a scrolling
    /// list. On a taller redraw, align each visible shortcut with its
    /// full-list index. Check the prompt, page, ticks, and private row.
    #[must_use]
    pub fn expands_options(&self, narrow: &Self) -> bool {
        let (Control::Native(new), Control::Native(old)) = (&self.control, &narrow.control) else {
            return false;
        };
        if self.kind != Kind::Grok
            || narrow.kind != self.kind
            || new.first != 1
            || old.first < 1
            || new.editor != old.editor
            || self.private != narrow.private
            || self.choice_prompt() != narrow.choice_prompt()
            || self.body.lines().next() != narrow.body.lines().next()
            || (old.selected == old.labels.len() + 1) != (new.selected == new.labels.len() + 1)
        {
            return false;
        }
        let offset = old.first - 1;
        new.labels
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(&old.labels))
            && match (&old.checks, &new.checks) {
                (None, None) => true,
                (Some(was), Some(now)) => {
                    (0..old.labels.len()).all(|i| was.contains(&i) == now.contains(&(i + offset)))
                }
                _ => false,
            }
    }

    /// [queue.changed] A private redraw can reveal more of the answer
    /// on either side of the cursor. Every visible line must match a
    /// contiguous portion of the full answer on the same page.
    #[must_use]
    pub fn expands_viewport(&self, narrow: &Self) -> bool {
        let (Control::Native(now), Control::Native(old)) = (&self.control, &narrow.control) else {
            return false;
        };
        if self.kind != Kind::Antigravity
            || narrow.kind != self.kind
            || old.editor != Editor::Viewport
            || !matches!(now.editor, Editor::Writing { .. })
            || old.checks != now.checks
            || old.selected != now.selected
            || old.labels != now.labels
            || !self
                .body
                .split_whitespace()
                .eq(narrow.body.split_whitespace())
        {
            return false;
        }
        self.write_in()
            .is_some_and(|text| matches_rows(text, narrow.private.iter().map(String::as_str), true))
    }
}

/// [queue.changed] Only the wide editor supplies the words. A break
/// may stand for one space or split a word. A scrollable editor can
/// also omit text at either end, but must match every visible row.
pub(super) fn matches_rows<'a>(
    text: &str,
    mut rows: impl Iterator<Item = &'a str> + Clone,
    scrolled: bool,
) -> bool {
    let Some(first) = rows.next().filter(|s| !s.is_empty()) else {
        return false;
    };
    text.match_indices(first).any(|(i, _)| {
        if i != 0 && !scrolled {
            return false;
        }
        let mut rest = &text[i + first.len()..];
        for part in rows.clone() {
            let Some(tail) = rest
                .strip_prefix(part)
                .or_else(|| rest.strip_prefix(' ')?.strip_prefix(part))
            else {
                return false;
            };
            rest = tail;
        }
        scrolled || rest.is_empty()
    })
}

/// [queue.changed] The client's cursor may be in the middle of a
/// line. Never clear the prefix alone or append to an unseen suffix.
pub(crate) fn editing(
    screen: &VtScreen,
    start: usize,
    column: usize,
    lines: &[&str],
    text: &mut String,
    caret: bool,
) -> Option<Editor> {
    let (row, col) = screen.cursor();
    let line = row.checked_sub(start)?;
    let part = *lines.get(line)?;
    let end = column + text_width(part);
    if col < column || end >= screen.cols() {
        return None;
    }
    let last = line + 1 == lines.len();
    if col > end {
        // [queue.changed] visible_lines trims the right margin. A
        // caret past the last word proves the spaces before it only
        // if the text width is unambiguous and the row fits.
        if !last
            || !caret
            || part.is_empty()
            || col >= screen.cols().saturating_sub(1)
            || crate::rows::reach(part) != end - column
        {
            return None;
        }
        text.extend(std::iter::repeat_n(' ', col - end));
    }
    Some(Editor::Writing {
        end: last && col >= end,
    })
}

/// A soft wrap can elide a word separator. A full, unbroken word
/// continues without a separator. Refuse to flatten an explicit break.
pub(crate) fn unwrapped(lines: &[&str], width: usize) -> Option<String> {
    let mut text = lines.first()?.to_string();
    for pair in lines.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let next = text_width(b.split(' ').next()?);
        let last = text_width(a.rsplit(' ').next()?);
        let used = text_width(a);
        if used + 1 + next <= width || a.is_empty() || b.is_empty() {
            return None;
        }
        if used < width || last + next <= width {
            text.push(' ');
        }
        text.push_str(b);
    }
    Some(text)
}
