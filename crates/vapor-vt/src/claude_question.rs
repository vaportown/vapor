// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.unsure] Claude Code's own question, when it takes one answer of a short list:
//!
//! ```text
//!   Ask · Parser
//!
//!   Which parser should stay?
//!   ❯ 1. Old
//!        Use the old one
//!     2. New
//!        Use the new one
//!     3. Type something else
//!
//!   ↑/↓ to navigate · enter to select · esc to cancel
//! ```
//!
//! Every part has its column, so a list in the question or in a description is no choice. The
//! last choice is a text field. It is never offered, and a draft in it leaves nothing to offer:
//! the client sends that draft along with any other choice. The client's report names the
//! question then, as it does for checkboxes and for several questions at once.

use crate::question::{Control, Kind, MAX_BYTES, MAX_ROWS, Question, Submit, safe};
use crate::rows::{
    above_title_rule, eq_norm_hint_rows, eq_norm_words, is_blank, split_once_hint_sep, text_width,
};

/// The key row of such a question, and what a narrow terminal leaves of it.
const KEYS: [&str; 2] = [
    "↑/↓ to navigate · enter to select · esc to cancel",
    "enter to select · esc to cancel",
];
const WRITE_IN: &str = "Type something else";
/// The columns before a label's second row and before a description.
const UNDER_LABEL: &str = "       ";
/// The columns that the client leaves free at the end of a row.
const MARGIN: usize = 2;

/// The question on the screen. Without the terminal's `columns`, every row ends its paragraph.
pub(crate) fn read(lines: &[String], columns: Option<usize>) -> Option<Question> {
    let lines = above_title_rule(lines);
    let keys = lines.iter().rposition(|row| !is_blank(row))?;
    if !KEYS
        .iter()
        .any(|known| eq_norm_hint_rows(&lines[keys..=keys], known))
    {
        return None;
    }
    let shown = &lines[(keys + 1).saturating_sub(MAX_ROWS)..=keys];
    let title = shown.iter().rposition(|row| is_title(row))?;
    let panel = &shown[title..];
    if panel.iter().map(String::len).sum::<usize>() > MAX_BYTES || !panel.iter().all(|r| safe(r)) {
        return None;
    }

    let (mut question, mut options) = (Vec::new(), Vec::<Vec<&str>>::new());
    let mut selected = None;
    for row in &panel[1..panel.len() - 1] {
        let next = options.len() + 1;
        if let Some((pointed, label)) = choice(row, next) {
            if pointed && selected.replace(next).is_some() {
                return None;
            }
            options.push(vec![label]);
        } else if is_blank(row) {
        } else if let Some(option) = options.last_mut() {
            option.push(row.strip_prefix(UNDER_LABEL)?);
        } else {
            let row = row.strip_prefix("  ")?;
            question.push(match row.strip_prefix('│') {
                Some(text) => (4, text.strip_prefix(' ').unwrap_or(text)),
                None => (2, row),
            });
        }
    }
    let write_in = options.pop()?;
    if !matches!(write_in[..], [label] if eq_norm_words(label, WRITE_IN)) {
        return None;
    }
    let selected = selected.filter(|n| *n <= options.len())?;

    let room =
        |column| columns.map_or(usize::MAX, |all: usize| all.saturating_sub(column + MARGIN));
    let (column, _) = *question.first()?;
    let question: Vec<_> = question.into_iter().map(|(_, row)| row).collect();
    let mut original = joined(&question, &joints(&question, room(column)));
    let mut labels = Vec::new();
    for option in &options {
        let mut joints = joints(option, room(UNDER_LABEL.len()));
        // Nothing on the screen tells the end of a long label from its description.
        let goes_on = joints
            .first_mut()
            .is_some_and(|first| std::mem::replace(first, "\n") != "\n");
        original.push_str("\n\n");
        original.push_str(&joined(option, &joints));
        let label = format!("{}{}", option[0], if goes_on { "…" } else { "" });
        // Nobody could tell which of two buttons with the same words is which.
        if labels.contains(&label) {
            return None;
        }
        labels.push(label);
    }
    let body: Vec<_> = panel.iter().map(|row| row.replacen('❯', " ", 1)).collect();
    Some(Question {
        original,
        control: Control::Choices { labels, selected },
        kind: Kind::Claude,
        pending: None,
        drawn_choice: false,
        submit: Submit::Enter,
        body: body.join("\n"),
        private: Vec::new(),
    })
}

/// `Ask`, then the question's short name if it has one. Several questions share a row of tabs.
fn is_title(row: &str) -> bool {
    row.strip_prefix("  ").is_some_and(|title| {
        let ask = split_once_hint_sep(title).map_or(title, |(ask, _)| ask);
        !title.starts_with(' ') && eq_norm_words(ask, "Ask")
    })
}

/// Whether the pointer is on the choice with this number, and the first row of its label.
fn choice(row: &str, number: usize) -> Option<(bool, &str)> {
    let (pointed, rest) = match row.strip_prefix("  ❯ ") {
        Some(rest) => (true, rest),
        None => (false, row.strip_prefix("    ")?),
    };
    let (digits, label) = rest.split_once(". ")?;
    let known = digits.len() == 1 && digits.parse() == Ok(number);
    (known && !is_blank(label)).then_some((pointed, label))
}

/// What stood between the rows before the client fitted its text into the terminal: a line break,
/// a space, or nothing in the middle of a word.
fn joints(rows: &[&str], room: usize) -> Vec<&'static str> {
    // The space after a full row begins the next one. Nobody sees it, but it takes a column.
    let mut carried = 0;
    let between = |pair: &[&str]| {
        let end = pair[0].rsplit(' ').next().unwrap_or_default();
        let next = pair[1].split(' ').next().unwrap_or_default();
        let letter = next.chars().next().map_or(0, char::len_utf8);
        let used = carried + text_width(pair[0]);
        let joint = if pair[0].is_empty() || next.is_empty() {
            "\n"
        } else if used + text_width(&next[..letter]) > room
            && text_width(end) + text_width(next) > room
        {
            // Only a word longer than a row is broken. So is text in a language without spaces.
            ""
        } else if used + 1 + text_width(next) > room {
            " "
        } else {
            "\n"
        };
        carried = usize::from(joint == " " && used >= room);
        joint
    };
    rows.windows(2).map(between).collect()
}

fn joined(rows: &[&str], joints: &[&str]) -> String {
    let joints = joints.iter().copied().chain([""]);
    rows.iter()
        .copied()
        .zip(joints)
        .flat_map(|(row, joint)| [row, joint])
        .collect()
}
