#![allow(unexpected_cfgs)]
// Kani sets cfg(kani).
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The question at the bottom of the active screen. A footer is evidence of a
//! dialog, never authority to type. Only a complete, known control yields input.

use crate::rows::{is_decorative, strip_box_frame};
use crate::{ProviderKind, claude_question, codex_screen, dialog};

pub(crate) const MAX_ROWS: usize = 80;
pub(crate) const MAX_BYTES: usize = 16_384;

#[derive(Clone, Eq, PartialEq)]
pub struct Question {
    /// Includes descriptions and navigation hints. No editor content.
    pub original: String,
    // Claude Code's prompt can itself contain several paragraphs.
    // Remember the boundary before appending labels and descriptions.
    pub(crate) claude_choices_at: Option<usize>,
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
            claude_choices_at: None,
            body,
            kind,
            control: Control::Preview,
            pending: None,
            drawn_choice: false,
            submit: Submit::Enter,
            private: Vec::new(),
        }
    }

    /// The same words remain when Claude Code opens the write-in editor.
    #[must_use]
    pub fn claude_choice_prompt(&self) -> Option<&str> {
        self.original.get(..self.claude_choices_at?)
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

/// The Codex editor shows at most six lines of text. Reserve room for
/// margins, the choice number, and the rest of the visible prompt before
/// starting a paste. A long word can wrap without a space.
#[must_use]
pub fn echo_fits(text: &str, panel: &Question, (height, width): (usize, usize)) -> bool {
    use unicode_width::UnicodeWidthStr;
    let cols = width.saturating_sub(10);
    let rows = height
        .saturating_sub(panel.original.lines().count())
        .saturating_add(1)
        .min(6);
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

// Both the question and a wrapped note can say "Question 1/2 next" or
// name a path. Codex follows the fraction with an unanswered count.
// Keep even a broken count as a boundary. Validate it before offering
// the form so an older heading can't lend it a page number.
fn request_header(rows: &[String]) -> bool {
    let first = strip_box_frame(&rows[0]);
    if !first.starts_with("Question ") || !first.contains('/') {
        return false;
    }
    match first.split_once(" · auto-resolves in ") {
        Some((counter, _)) => dialog::question_counter(&[counter]).is_some(),
        None => dialog::question_counter(rows).is_some(),
    }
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
        Kind::Request => request_header(&lines[i..]),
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
        claude_choices_at: None,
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
    let start = (0..stop).rfind(|&i| {
        let row = strip_box_frame(&visible[i]);
        match kind {
            Kind::Request => request_header(&visible[i..stop]),
            // A single question has no counter. A status in an earlier
            // message must never widen the boundary into scrollback.
            Kind::Async => navigation && async_total(row).is_some(),
            Kind::Confirm => row == "Submit with unanswered questions?",
            Kind::Claude | Kind::Antigravity | Kind::Queue => false,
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
            claude_choices_at: None,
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
                && let Some(head) = visible[..paragraph].iter().rposition(|s| s.trim() == QUEUE)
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
            if !dialog::numbered_question(&[counter]) {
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
        } else if let Some((n, label)) = option(literal) {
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
        let draft = &region[private..stop - start];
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
        private_rows = draft.to_vec();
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
    // Changing a key binding must also invalidate an in-flight step.
    body.extend_from_slice(&end[index..]);
    let body = body.join("\n");
    original.extend_from_slice(&end[index..]);
    Some(Question {
        claude_choices_at: None,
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
    if async_total(first).is_some() {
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
        claude_choices_at: None,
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
        && async_total(row).is_none()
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
        } else if options {
            if blank {
                return None;
            }
            row.strip_prefix("    ")?;
        } else {
            row.strip_prefix("  ").filter(|s| !s.starts_with(' '))?;
            // Codex can print another paragraph before the choices.
            // Only the opening paragraph has the question marker. Leave
            // the rest for the editor with its own verified boundary.
            extra_paragraph |= blank;
            if extra_paragraph {
                if !prompt_line(row) {
                    return None;
                }
            } else {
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
            let (count, above) = codex_screen::queued_input(rows)?;
            Some(queued_panel(above, count))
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
