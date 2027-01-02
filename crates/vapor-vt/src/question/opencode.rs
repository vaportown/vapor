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
    if !many {
        return Some((false, row));
    }
    if let Some(label) = row.strip_prefix("[✓] ") {
        return Some((true, label));
    }
    Some((false, row.strip_prefix("[ ] ")?))
}

/// The key bar wraps by columns on a narrow terminal. The last row of
/// the form tells an active editor from a checked answer in the menu.
fn layout<'a>(body: &'a [&'a str], many: bool, title: &str) -> Option<(&'a [&'a str], bool)> {
    let (body, editing, tabs) = match body {
        [body @ .., "", "enter submit  esc close"] if !many => (body, true, false),
        [body @ .., "", "⇆ tab  enter confirm  esc close"] if !many => (body, true, true),
        [body @ .., "", "⇆ tab  enter done  esc close"] if many => (body, true, true),
        [body @ .., "", "↑↓ select  enter submit  esc dismiss"] if !many => {
            (body, false, false)
        }
        [
            body @ ..,
            "",
            "⇆ tab  ↑↓ select  enter confirm  esc dismiss",
        ] if !many => (body, false, true),
        [body @ .., "", "⇆ tab  ↑↓ select  enter toggle  esc dismiss"] if many => {
            (body, false, true)
        }
        [body @ .., "", top, bottom]
            if !many && same(top, "↑↓ enter submit esc") && same(bottom, "select dismiss") =>
        {
            (body, false, false)
        }
        [body @ .., "", top, bottom]
            if same(top, "⇆ ↑↓ enter esc")
                && same(
                    bottom,
                    if many {
                        "tab select toggle dismiss"
                    } else {
                        "tab select confirm dismiss"
                    },
                ) =>
        {
            (body, false, true)
        }
        _ => return None,
    };
    if !tabs {
        return Some((body, editing));
    }
    let [tabs, "", body @ ..] = body else {
        return None;
    };
    let title = title.rsplit_once(" · ").map_or(title, |(name, _)| name);
    if !tabs.ends_with("  Submit") || !tabs.split("  ").any(|name| same(name, title)) {
        return None;
    }
    Some((body, editing))
}

/// Read the active custom reply, including any other boxes checked on
/// that page. On an incomplete redraw the original options remain with
/// the broker, which rechecks the live form before posting any answer.
#[must_use]
pub fn opencode_write_in(
    screen: &VtScreen,
    lines: &[String],
    prompt: &str,
    labels: &[&str],
    many: bool,
) -> Option<(String, Vec<usize>)> {
    if !(1..=32).contains(&labels.len()) || !screen.frame_complete() || !screen.drawn_since_resize()
    {
        return None;
    }
    if lines.len() != screen.rows() {
        return None;
    }
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let top = (end.saturating_sub(MAX_ROWS)..end).rfind(|&i| lines[i] == "  ┃  Questions")?;
    let rows = &lines[top..=end];
    if rows.iter().map(String::len).sum::<usize>() > MAX_BYTES {
        return None;
    }
    let frame = rows
        .iter()
        .map(|s| {
            if s == "  ┃" {
                Some("")
            } else {
                s.strip_prefix("  ┃  ")
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let ["Questions", "", body @ .., ""] = &frame[..] else {
        return None;
    };
    let (title, expected) = prompt.split_once('\n')?;
    let (body, active) = layout(body, many, title)?;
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
    // line when a long unbroken word fills a multiselect row.
    let split = many && rest.len() > 1 && rest[1].starts_with(".     ") && digits == 1;
    let mut first = if split {
        indent -= 1;
        rest.first()?.strip_prefix(&format!("{number} [✓] "))?
    } else {
        let (selected, text) = option(rest.first()?, number, many)?;
        if many && !selected {
            return None;
        }
        text
    };
    let marked = !active && !many;
    if marked {
        first = first.strip_suffix('✓')?;
    }
    let mut parts = vec![first];
    let pad = " ".repeat(indent);
    for (i, line) in rest[1..].iter().enumerate() {
        parts.push(line.strip_prefix(if split && i == 0 { ".     " } else { &pad })?);
    }
    let column = indent + 5;
    let row = end.checked_sub(rest.len() + 2)?;
    if active {
        editing(screen, row, column, &parts)?;
    }
    let width = screen
        .cols()
        .saturating_sub(column + 5 + usize::from(marked));
    let text = unwrapped(&parts, width)?;
    if !safe(&text)
        || super::folded_answer(&text)
        || text.trim().is_empty()
        || text == "Type your own answer" && (!active || screen.cursor() == (row, column))
    {
        return None;
    }
    Some((text, picks))
}
