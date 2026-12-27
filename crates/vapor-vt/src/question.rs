#![allow(unexpected_cfgs)]
// Kani sets cfg(kani).
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The question at the bottom of the active screen. A footer is evidence of a
//! dialog, never authority to type. Only a complete, known control yields input.

use crate::rows::{above_title_rule, is_decorative, split_once_hint_sep, strip_box_frame};
use crate::{ProviderKind, codex_screen, dialog};

const MAX_ROWS: usize = 80;
const MAX_BYTES: usize = 16_384;

#[derive(Clone, Eq, PartialEq)]
pub struct Question {
    /// Includes descriptions and navigation hints. No editor content.
    pub original: String,
    pub control: Control,
    pub kind: Kind,
    /// Known number of pending Codex questions, independent of the cursor.
    pub pending: Option<u32>,
    pub submit: Submit,
    /// Identity excludes the pointer but includes the whole visible list.
    pub body: String,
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
    Queue,
}

#[derive(Clone, Eq, PartialEq)]
pub enum Control {
    Preview,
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

fn safe(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn position(number: &[u8]) -> Option<usize> {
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

fn option(line: &str) -> Option<(usize, &str)> {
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

// Match the final control cluster. A later editor, search, or status line ends it.
fn footer(provider: ProviderKind, rows: &[&str]) -> Option<(Kind, usize, bool)> {
    for start in (rows.len().saturating_sub(5)..rows.len()).rev() {
        let text = rows[start..].join(" ");
        let parts = text
            .split_whitespace()
            .filter(|s| !matches!(*s, "|" | "·"))
            .collect::<Vec<_>>()
            .join(" ");
        match provider {
            ProviderKind::ClaudeCode
                if parts == "↑/↓ to navigate Enter to select Esc to cancel" =>
            {
                return Some((Kind::Claude, start, true));
            }
            ProviderKind::Codex if parts == "Press enter to confirm or esc to go back" => {
                return Some((Kind::Confirm, start, true));
            }
            ProviderKind::Codex
                if parts.contains(" submit ⌃] skip")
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
            ProviderKind::Codex
                if (parts.contains(" to submit answer") || parts.contains(" to submit all"))
                    && (parts.ends_with(" to interrupt")
                        || parts.ends_with("to submit answer")) =>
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

pub(super) fn panel(provider: ProviderKind, lines: &[String]) -> Option<Question> {
    let lines = match provider {
        ProviderKind::ClaudeCode => above_title_rule(lines),
        ProviderKind::Codex => lines,
        ProviderKind::Antigravity => return None,
    };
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
                "cancel",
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
    let (kind, index, known) = footer(provider, &end)?;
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
            Kind::Claude => split_once_hint_sep(row)
                .is_some_and(|(k, t)| k.trim() == "Ask" && !t.trim().is_empty()),
            Kind::Queue => false,
        }
    });
    // A single remaining question loses its counter. If navigation is
    // visible but the counter is clipped, the total is unknown.
    let pending = match (kind, start) {
        (Kind::Async, Some(i)) => async_total(strip_box_frame(&visible[i])),
        (Kind::Async, None) if !navigation && binding.ends_with("main prompt") => Some(1),
        _ => None,
    };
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
    let pointer = if kind == Kind::Claude { '❯' } else { '›' };
    let mut labels = Vec::new();
    let mut selected = None;
    let mut text = false;
    let mut valid = (known || notes || window.is_some() || submit != Submit::Enter)
        && timer.is_none_or(|(_, seconds)| seconds > 6);
    let mut first = None;
    let mut notes_visible = false;
    let mut original = Vec::new();
    let mut body = Vec::new();
    let mut has_prompt = false;
    let mut last_option = None;
    let mut selected_row = None;
    let mut column = None;
    let mut ambiguous_rows = false;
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
        let pointed = row.starts_with(pointer);
        let literal = row.strip_prefix(pointer).unwrap_or(row).trim_start();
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
        let private = selected_row.unwrap_or(i).min(i);
        original.truncate(private);
        body.truncate(private);
        valid = false;
    }
    let control = if !valid {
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
        original: original.join("\n"),
        kind,
        submit,
        body,
        control,
        pending,
    })
}

/// Only a single, focused panel may receive keys. Pane dividers do not
/// identify the keyboard owner.
#[must_use]
pub fn read_question(provider: ProviderKind, lines: &[String]) -> Option<Question> {
    if provider == ProviderKind::Codex {
        if let Some((left, right, _)) = codex_screen::split_side_panes(lines) {
            let ((Some(mut q), None) | (None, Some(mut q))) =
                (panel(provider, &left), panel(provider, &right))
            else {
                return None;
            };
            q.control = Control::Preview;
            return Some(q);
        }
        if let Some(count) = codex_screen::queued_count(lines) {
            let label = if count == 1 {
                "1 question".to_owned()
            } else {
                format!("{count} questions")
            };
            return Some(Question {
                original: format!("Queued follow-up inputs\n{label}"),
                body: label,
                control: Control::Reveal,
                kind: Kind::Queue,
                pending: Some(count),
                submit: Submit::Enter,
            });
        }
    }
    panel(provider, lines)
}
