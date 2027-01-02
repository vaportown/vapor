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
//! last choice is a text field. Claude Code sends its words along with a named answer.
//! Read it separately and verify the empty field before selecting a replacement.

use crate::question::{
    Control, Editor, Kind, MAX_BYTES, MAX_ROWS, Native, Question, Submit, repeats_button, safe,
};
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

/// The key row distinguishes a submit button from a text field.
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
pub(crate) fn read(lines: &[String], screen: Option<&crate::VtScreen>) -> Option<Question> {
    let columns = screen.map(crate::VtScreen::cols);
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
    let top = keys + 1 - panel.len();
    let drawn = screen.filter(|s| s.bold_lead(top));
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
    let mut checked = Vec::new();
    let mut last_option = 0;
    for (i, row) in rows.iter().enumerate() {
        let next = options.len() + 1;
        if let Some((pointed, label)) = choice(row, next) {
            if pointed && selected.replace(next).is_some() {
                return None;
            }
            last_option = top + panel.len() - content.len() + i;
            let label = if boxes {
                if let Some(label) = label.strip_prefix("[✔] ") {
                    checked.push(next - 1);
                    label
                } else {
                    label.strip_prefix("[ ] ")?
                }
            } else {
                label
            };
            options.push(vec![label]);
        } else if is_blank(row) {
        } else if let Some(option) = options.last_mut() {
            let under = row.strip_prefix(UNDER_LABEL)?;
            option.push(if boxes {
                under.strip_prefix("    ")?
            } else {
                under
            });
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
    // [queue.unsure] Claude focuses the editor as soon as the pointer
    // reaches it. With a selection footer the last row could instead
    // be a named answer, and pressing Enter there would submit it.
    if editing != (selected == Some(options.len() + 1))
        || !editing
            && drawn.is_none()
            && !matches!(write_in[..], [label] if eq_norm_words(label, WRITE_IN))
    {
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
    if drawn.is_none() && (tabbed || boxes || editing || write_in != [WRITE_IN]) {
        return Some(Question::preview(
            Kind::Claude,
            original,
            question.join("\n"),
        ));
    }
    let selected = selected.unwrap_or(options.len() + 2);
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
    if let Some(screen) = drawn {
        let column = if boxes { 11 } else { 7 };
        let marked = checked.last() == Some(&labels.len());
        if marked {
            checked.pop();
        }
        // The active editor reserves one more cell for the caret.
        let available = room(column).saturating_sub(usize::from(editing));
        let mut text = joined(&write_in, &joints(&write_in, available));
        let editor = if editing {
            // [queue.changed] Claude renders the first letter of the
            // hint under an inverse cursor. The rest must be dim.
            let empty = write_in == [WRITE_IN]
                && !marked
                && screen.cursor() == (last_option, column)
                && screen.dim_from(last_option, column + 1);
            if empty {
                text.clear();
                Editor::Writing { end: true }
            } else if !text.is_empty() && screen.cursor() == (last_option + write_in.len(), column)
            {
                // Ctrl+U clears one visual row and can leave the
                // cursor on the empty continuation below the prefix.
                Editor::Writing { end: true }
            } else if let Some(cursor) =
                // Claude paints the caret itself and parks the hidden
                // terminal cursor on the same cell.
                crate::question::editing(
                    screen,
                    last_option,
                    column,
                    &write_in,
                    &mut text,
                    true,
                )
            {
                cursor
            } else {
                return Some(Question::preview(
                    Kind::Claude,
                    original[..prompt_end].into(),
                    question.join("\n"),
                ));
            }
        } else if write_in == [WRITE_IN] && !marked {
            text.clear();
            Editor::Menu
        } else {
            Editor::Saved
        };
        let identity = panel[..panel.len() - content.len()]
            .join("\n")
            .replace(" ✔", "");
        let field = Native {
            first: 1,
            labels,
            selected,
            checks: boxes.then_some(checked),
            editor,
        };
        return field.panel(
            Kind::Claude,
            &original[..prompt_end],
            &original[prompt_end + 2..],
            &identity,
            text,
        );
    }
    let selected = (selected <= options.len()).then_some(selected)?;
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
