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
//! the client sends that draft along with any other choice. On a page of tabs or checkboxes
//! only the prompt is public. The person finishes the form in Claude Code.

use crate::question::{Control, Kind, MAX_BYTES, MAX_ROWS, Question, Submit, repeats_button, safe};
use crate::rows::{
    above_title_rule, contains_ci, eq_norm_hint_rows, eq_norm_words, hint_clauses, is_blank,
    split_once_hint_sep, strip_prefix_norm_words, text_width,
};

const WRITE_IN: &str = "Type something else";
const TABS: &str = "  Ask  ";
/// The columns before a label's second row and before a description.
const UNDER_LABEL: &str = "       ";
/// The columns that the client leaves free at the end of a row.
const MARGIN: usize = 2;

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Select,
    Toggle,
    Confirm,
    Write,
    WriteChecked,
}

/// Only these two single-choice bindings can authorize a key. The tabs,
/// checkboxes and write-in editor are read-only in Vapor.
fn controls(panel: &[String], tabbed: bool) -> Option<(&[String], Action)> {
    let (keys, rows) = panel.split_last()?;
    let last = std::slice::from_ref(keys);
    if eq_norm_hint_rows(last, "enter to select · esc to cancel")
        || !tabbed && eq_norm_hint_rows(last, "↑/↓ to navigate · enter to select · esc to cancel")
    {
        return Some((rows, Action::Select));
    }
    // The name of the external editor can wrap onto the cancel row.
    let joined;
    let (keys, rows) = match rows.split_last() {
        Some((above, rest)) if contains_ci(above, "ctrl+g") => {
            joined = format!("{above} {keys}");
            (joined.as_str(), rest)
        }
        _ => (keys.as_str(), rows),
    };
    let mut hints = hint_clauses(keys).peekable();
    hints.next_if(|key| eq_norm_words(key, "↑/↓ to navigate"));
    let switches = hints
        .next_if(|key| eq_norm_words(key, "←/→ to switch"))
        .is_some();
    if switches && !tabbed {
        return None;
    }
    let key = hints.next()?;
    let editing = hints
        .next_if(|hint| {
            strip_prefix_norm_words(hint, "ctrl+g to edit in").is_some_and(|name| !is_blank(name))
        })
        .is_some();
    let action = match (key, editing) {
        (key, false) if switches && eq_norm_words(key, "enter to select") => Action::Select,
        (key, false) if eq_norm_words(key, "space to toggle") => Action::Toggle,
        (key, false) if eq_norm_words(key, "enter to confirm") => Action::Confirm,
        (key, true) if eq_norm_words(key, "enter to submit") => Action::Write,
        (key, true) if eq_norm_words(key, "enter to confirm") => Action::WriteChecked,
        _ => return None,
    };
    (eq_norm_words(hints.next()?, "esc to cancel") && hints.next().is_none())
        .then_some((rows, action))
}

/// Without the terminal width, every row ends its paragraph.
pub(crate) fn read(lines: &[String], columns: Option<usize>) -> Option<Question> {
    let lines = above_title_rule(lines);
    let keys = lines.iter().rposition(|row| !is_blank(row))?;
    if !contains_ci(&lines[keys], "cancel") {
        return None;
    }
    let shown = &lines[(keys + 1).saturating_sub(MAX_ROWS)..=keys];
    let title = shown
        .iter()
        .rposition(|row| is_title(row) || row.starts_with(TABS))?;
    let panel = &shown[title..];
    if panel.iter().map(String::len).sum::<usize>() > MAX_BYTES || !panel.iter().all(|r| safe(r)) {
        return None;
    }
    let tabbed = panel[0].trim_end().starts_with(TABS);
    let content = if tabbed {
        after_tabs(panel)?
    } else {
        &panel[1..]
    };
    let (mut rows, action) = controls(content, tabbed)?;
    let boxes = matches!(
        action,
        Action::Toggle | Action::Confirm | Action::WriteChecked
    );
    let confirms = action == Action::Confirm;
    let editing = matches!(action, Action::Write | Action::WriteChecked);
    if boxes {
        let last = rows.iter().rposition(|row| !is_blank(row))?;
        let prefix = if confirms { "  ❯    " } else { UNDER_LABEL };
        let expected = if tabbed { "Next" } else { "Submit" };
        if rows[last].strip_prefix(prefix)?.trim_end() != expected {
            return None;
        }
        rows = &rows[..last];
    }

    let (mut question, mut options) = (Vec::new(), Vec::<Vec<&str>>::new());
    let mut selected = None;
    for row in rows {
        let next = options.len() + 1;
        if let Some((pointed, label)) = choice(row, next) {
            if pointed && selected.replace(next).is_some() {
                return None;
            }
            let label = if boxes {
                label
                    .strip_prefix("[ ] ")
                    .or_else(|| label.strip_prefix("[✔] "))?
            } else {
                label
            };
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
    // On the final page everything above the buttons is a staged answer.
    if tabbed
        && action == Action::Select
        && selected.is_some()
        && let [submit, cancel] = &options[..]
        && submit == &["Submit answers"]
        && cancel == &["Cancel"]
    {
        let label = submit[0].to_owned();
        return Some(Question::preview(Kind::Claude, label.clone(), label));
    }
    let write_in = options.pop()?;
    if editing {
        if selected != Some(options.len() + 1) {
            return None;
        }
    } else if !matches!(write_in[..], [label] if eq_norm_words(label, WRITE_IN)) {
        return None;
    }
    if options.is_empty() || confirms == selected.is_some() {
        return None;
    }

    let room =
        |column| columns.map_or(usize::MAX, |all: usize| all.saturating_sub(column + MARGIN));
    let (column, _) = *question.first()?;
    let question: Vec<_> = question.into_iter().map(|(_, row)| row).collect();
    let mut original = joined(&question, &joints(&question, room(column)));
    // The client can change the case of a shortcut. A change in the
    // placeholder itself can be the person's saved write-in.
    if tabbed || boxes || editing || write_in != [WRITE_IN] {
        return Some(Question::preview(
            Kind::Claude,
            original,
            question.join("\n"),
        ));
    }
    let selected = selected.filter(|n| *n <= options.len())?;
    let prompt_end = original.len();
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
        if repeats_button(&labels, &label) {
            original.truncate(prompt_end);
            return Some(Question::preview(
                Kind::Claude,
                original,
                question.join("\n"),
            ));
        }
        labels.push(label);
    }
    let body: Vec<_> = panel.iter().map(|row| row.replacen('❯', " ", 1)).collect();
    Some(Question {
        original,
        choices_at: Some(prompt_end),
        control: Control::Choices { labels, selected },
        kind: Kind::Claude,
        pending: None,
        drawn_choice: false,
        submit: Submit::Enter,
        body: body.join("\n"),
        private: Vec::new(),
    })
}

// At 40 columns even two tabs can put Submit on the next row.
// They wrap at the three spaces separating labels, before the gap.
fn after_tabs(panel: &[String]) -> Option<&[String]> {
    let gap = panel.iter().position(|row| is_blank(row))?;
    let (header, content) = panel.split_at(gap);
    if !header.iter().skip(1).all(|row| row.starts_with("   ")) {
        return None;
    }
    let names: String = header.iter().map(|row| row.trim_end()).collect();
    let (first, rest) = names
        .strip_prefix(TABS)?
        .strip_suffix("   Submit")?
        .split_once("   ")?;
    (!is_blank(first) && !is_blank(rest)).then_some(content)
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
