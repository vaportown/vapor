// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.changed] OpenCode's form API returns the choices but leaves an
//! unfinished answer in the TUI. Bind the focused input to the broker's
//! exact field. This reader has no authority to answer or send a key.

use super::{MAX_BYTES, MAX_ROWS, editing, safe, unwrapped};
use crate::VtScreen;

fn same(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

fn option(row: &str, number: usize, many: bool) -> Option<(bool, &str)> {
    let row = row.strip_prefix(&format!("{number}. "))?;
    if many {
        checkbox(row)
    } else {
        Some((false, row))
    }
}

fn checkbox(row: &str) -> Option<(bool, &str)> {
    if let Some(label) = row.strip_prefix("[✓] ") {
        return Some((true, label));
    }
    Some((false, row.strip_prefix("[ ] ")?))
}

/// OpenCode wraps each shortcut in its own column. Check every key
/// and its label, even if only one word moved to the next line.
fn shortcuts(bar: &[&str], many: bool) -> Option<(bool, bool)> {
    let [top, lower @ ..] = bar else {
        return None;
    };
    let tabs = top.starts_with('⇆');
    let editing = !top.contains("↑↓");
    if many && !tabs
        || lower.len() > 2
        || lower.iter().any(|s| !s.is_ascii() || s.trim().is_empty())
    {
        return None;
    }
    let enter = match (many, tabs, editing) {
        (true, _, true) => "done",
        (true, _, false) => "toggle",
        (false, true, _) => "confirm",
        (false, false, _) => "submit",
    };
    let keys = [
        tabs.then_some(("⇆", "tab")),
        (!editing).then_some(("↑↓", "select")),
        Some(("enter", enter)),
        Some(("esc", if editing { "close" } else { "dismiss" })),
    ];
    let mut keys = keys.into_iter().flatten().peekable();
    let mut start = 0;
    while let Some((key, label)) = keys.next() {
        let end = match keys.peek() {
            Some((next, _)) => top.find(next)?,
            None => top.len(),
        };
        if end != top.len() && !top[..end].ends_with("  ") {
            return None;
        }
        let head = top.get(start..end)?.trim_end().strip_prefix(key)?;
        let mut remaining = if head.is_empty() {
            label
        } else {
            label.strip_prefix(head.strip_prefix(' ')?)?
        };
        // Each arrow occupies one cell. Continuations are ASCII.
        let left = top[..start].chars().count();
        let right = if end == top.len() {
            usize::MAX
        } else {
            top[..end].chars().count()
        };
        for row in lower {
            let part = row.get(left..right.min(row.len())).unwrap_or("").trim_end();
            remaining = remaining.strip_prefix(part)?;
        }
        if !remaining.is_empty() {
            return None;
        }
        start = end;
    }
    Some((editing, tabs))
}

fn layout<'a>(
    body: &'a [&'a str],
    many: bool,
    title: &str,
) -> Option<(&'a [&'a str], bool, usize)> {
    let at = body.iter().rposition(|s| s.is_empty())?;
    let bar = &body[at + 1..];
    let (editing, tabs) = shortcuts(bar, many)?;
    let body = &body[..at];
    if !tabs {
        return Some((body, editing, bar.len()));
    }
    let [tabs, "", body @ ..] = body else {
        return None;
    };
    let title = title.rsplit_once(" · ").map_or(title, |(name, _)| name);
    if !tabs.ends_with("  Submit") || !tabs.split("  ").any(|name| same(name, title)) {
        return None;
    }
    Some((body, editing, bar.len()))
}

/// Read the active custom reply, including the boxes checked on that
/// page. Empty text means the field shows its original hint.
/// A missing or incomplete editor cannot prove that a draft was cleared.
/// Supply the last verified edit only for this same live field.
#[must_use]
pub fn opencode_write_in(
    screen: &VtScreen,
    lines: &[String],
    prompt: &str,
    labels: &[&str],
    many: bool,
    previous: Option<&str>,
) -> Option<(String, Vec<usize>)> {
    if !(1..=32).contains(&labels.len()) || !screen.frame_complete() || !screen.drawn_since_resize()
    {
        return None;
    }
    if lines.len() != screen.rows() {
        return None;
    }
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let (top, rail) =
        (end.saturating_sub(MAX_ROWS)..end)
            .rev()
            .find_map(|i| match lines[i].as_str() {
                "  ┃  Questions" => Some((i, "  ┃")),
                " ┃  Questions" => Some((i, " ┃")),
                _ => None,
            })?;
    let margin = rail.chars().count() + 2;
    // Some column widths reserve a third row for two lines of
    // shortcuts. Both padding rows must carry the same rail.
    let end = if lines[end] == rail && lines[end - 1] == rail {
        end - 1
    } else {
        end
    };
    let rows = &lines[top..=end];
    if rows.iter().map(String::len).sum::<usize>() > MAX_BYTES {
        return None;
    }
    let frame = rows
        .iter()
        .map(|s| {
            let line = s.strip_prefix(rail)?;
            if line.is_empty() {
                Some("")
            } else {
                line.strip_prefix("  ")
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let ["Questions", "", body @ .., ""] = &frame[..] else {
        return None;
    };
    let (title, expected) = prompt.split_once('\n')?;
    let (body, active, footer) = layout(body, many, title)?;
    let first = body.iter().position(|s| s.starts_with("1. "))?;
    let mut offered = body[..first].join(" ");
    let mut rest = &body[first..];
    let mut picks = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        let (selected, start) = option(rest.first()?, i + 1, many)?;
        if selected {
            picks.push(i);
        }
        let next = rest[1..].iter().position(|s| !s.starts_with(' '))? + 1;
        let mut heading = start.to_owned();
        for more in &rest[1..next] {
            heading.push(' ');
            heading.push_str(more.trim());
        }
        let mut words = heading.split_whitespace();
        if !label
            .split_whitespace()
            .all(|word| words.next() == Some(word))
        {
            return None;
        }
        if words.next().is_some() {
            // The broker includes a label in the prompt only when it
            // also included the description on the following row.
            offered.push(' ');
            offered.push_str(&heading);
        }
        rest = &rest[next..];
    }
    if !same(&offered, expected) {
        return None;
    }
    let number = labels.len() + 1;
    let digits = number.to_string().len();
    let mut indent = digits + 2 + if many { 4 } else { 0 };
    // OpenCode can wrap the period of the number onto the next
    // line when a word or the hint fills a multiselect row.
    let split = many && rest.len() > 1 && rest[1].starts_with(".     ") && digits == 1;
    let (selected, mut first) = if split {
        indent -= 1;
        checkbox(rest.first()?.strip_prefix(&format!("{number} "))?)?
    } else {
        option(rest.first()?, number, many)?
    };
    if active && many && !selected {
        return None;
    }
    let marked = !active && !many && first.ends_with('✓');
    if marked {
        first = first.strip_suffix('✓')?;
    }
    let mut parts = vec![first];
    let pad = " ".repeat(indent);
    for (i, line) in rest[1..].iter().enumerate() {
        parts.push(line.strip_prefix(if split && i == 0 { ".     " } else { &pad })?);
    }
    let column = indent + margin;
    let row = end.checked_sub(rest.len() + 1 + footer)?;
    let width = screen
        .cols()
        .saturating_sub(column + margin + usize::from(marked));
    if parts.iter().any(|s| super::text_width(s) > width) {
        return None;
    }
    let mut text = unwrapped(&parts, width)?;
    if active {
        editing(
            screen,
            row,
            column,
            &parts,
            &mut text,
            screen.cursor_shown(),
        )?;
    } else if !marked
        && selected
        && let Some(last) = previous
        && last.trim_end_matches(' ') == text
    {
        // The checkbox row has no mark after the last word. Only
        // restore blanks seen under the caret on this exact answer.
        text.push_str(&last[text.len()..]);
    }
    // A paste can skip the draw with the cursor on the empty field.
    // An unmarked row proves it was empty only for an exact hint.
    if !active && !selected && !marked {
        return (text == "Type your own answer").then_some((String::new(), picks));
    }
    if active && screen.cursor() == (row, column) && text == "Type your own answer" {
        return Some((String::new(), picks));
    }
    if !safe(&text)
        || super::folded_answer(&text)
        || text.trim().is_empty()
        || !active && text == "Type your own answer"
    {
        return None;
    }
    Some((text, picks))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [queue.changed] A single key description can wrap before the
    // others. All the labels have to belong to their own columns.
    #[test]
    fn opencode_checks_every_key_on_wrapped_menus() {
        for bar in [
            &["↑↓ select  enter submit  esc dismiss"][..],
            &["↑↓ select  enter        esc dismiss", "           submit"],
            &[
                "↑↓        enter submit  esc",
                "select                  dismiss",
            ],
            &["↑↓        enter       esc", "select    submit      dismiss"],
        ] {
            let mut form = vec!["Choose", ""];
            form.extend_from_slice(bar);
            assert!(layout(&form, false, "Format").is_some(), "{bar:?}");
            assert!(layout(&form, true, "Format").is_none());
        }
        for bar in [
            &[
                "⇆ tab  ↑↓ select  enter        esc dismiss",
                "                  toggle",
            ][..],
            &[
                "⇆ tab  ↑↓        enter toggle  esc",
                "       select                  dismiss",
            ],
            &[
                "⇆   ↑↓     enter   esc",
                "ta  selec  toggle  dismi",
                "b   t              ss",
            ],
        ] {
            let mut form = vec!["Target  Submit", "", "Choose", ""];
            form.extend_from_slice(bar);
            assert!(layout(&form, true, "Target").is_some(), "{bar:?}");
            assert!(layout(&form, false, "Target").is_none());
        }
        for wrong in [
            "submit",
            "           submit extra",
            "           confirm",
            "",
        ] {
            assert!(
                layout(
                    &["Choose", "", "↑↓ select  enter        esc dismiss", wrong],
                    false,
                    "Format"
                )
                .is_none()
            );
        }
    }
}
