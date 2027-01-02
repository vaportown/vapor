// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Grok Build's AskQuestion panel. The number beside a radio button sends
//! the answer. The same key in a group or a checkbox list only edits it.

use crate::{
    VtScreen,
    question::{Control, Kind, MAX_BYTES, MAX_ROWS, Question, Submit},
};

/// [queue.unsure] A form can be open while the person types below its choices.
/// Do not copy the contents of the write-in, even on the way out of the editor.
pub(crate) fn read(lines: &[String], screen: Option<&VtScreen>) -> Option<Question> {
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let bar = lines[end].trim().strip_suffix("[unified]")?.trim_end();
    let key = bar.split_whitespace().next()?;
    if !bar.starts_with("Tab:next answer") && key != "Enter:submit" {
        return None;
    }
    let mut rows = lines[..end]
        .iter()
        .rev()
        .skip_while(|r| r.trim().is_empty())
        .peekable();
    let mut panel = Vec::new();
    let mut room = MAX_BYTES;
    while let Some(text) = rows.peek().and_then(|l| l.strip_prefix("  ┃")) {
        room = room.checked_sub(text.len())?;
        if panel.len() == MAX_ROWS {
            return None;
        }
        panel.push(text.trim_end());
        rows.next();
    }
    panel.reverse();
    let status = rows.find(|l| !l.trim().is_empty()).map(|l| l.trim());
    let [.., other, "", hint, ""] = panel.as_slice() else {
        return None;
    };
    // In a narrow pane the group counter can replace all the arrows.
    let grouped = hint.trim_start().strip_prefix('[').is_some_and(|counter| {
        counter.split_once('/').is_some_and(|(page, rest)| {
            !page.is_empty()
                && page.bytes().all(|c| c.is_ascii_digit())
                && rest.starts_with(|ch: char| ch.is_ascii_digit())
        })
    });
    if !(other.starts_with("  z (") || other.starts_with("  z ["))
        || !(hint.contains("↑/↓") || grouped)
        || !hint.contains("Enter:")
    {
        return None;
    }
    let mut q = Question {
        original: "Answer in Grok Build.".into(),
        kind: Kind::Grok,
        control: Control::Preview,
        submit: Submit::Enter,
        pending: None,
        drawn_choice: false,
        body: String::new(),
        private: Vec::new(),
    };
    // A clipped group counter or a draft can change the meaning of a digit.
    // Only a complete radio group with its question and empty write-in is actionable.
    if let Some(screen) = screen
        && screen.frame_complete()
        && screen.drawn_since_resize()
        && screen.uneven_rows(screen.rows()) == 0
        && let Some(status) = status.and_then(|s| s.strip_prefix("◆ Waiting for answers: "))
        && status.ends_with("[stop]")
        && matches!(
            bar.split_whitespace().collect::<Vec<_>>().as_slice(),
            ["Tab:next", "answer", "│", "Esc:scrollback"]
                | [
                    "Tab:next",
                    "answer",
                    "│",
                    "Esc:scrollback",
                    "│",
                    "Shift+x:dismiss"
                ]
        )
        && let Some((title, labels)) = single(&panel)
        // A redraw can replace the heading before the choices arrive.
        && status.split_once('…').is_some_and(|(visible, _)| {
            !visible.is_empty() && title.starts_with(visible)
        })
    {
        q.original = title.to_owned();
        q.body = std::iter::once(title)
            .chain(labels.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        q.control = Control::Numbered(labels);
    }
    Some(q)
}

fn single<'a>(panel: &[&'a str]) -> Option<(&'a str, Vec<String>)> {
    let [
        "",
        title,
        "",
        "",
        answers @ ..,
        "  z (○) Type your answer here",
        "",
        hint,
        "",
    ] = panel
    else {
        return None;
    };
    if !(2..=9).contains(&answers.len())
        || !matches!(
            hint.split_whitespace().collect::<Vec<_>>().as_slice(),
            ["↑/↓", "navigate", "Enter:submit"]
                | ["↑/↓", "navigate", "·", "y", "copy", "Enter:submit"]
        )
    {
        return None;
    }
    let plain = |s: &str| !s.is_empty() && s.trim() == s && !s.ends_with(['…', '⋯']);
    let title = title.strip_prefix("  ")?;
    if !plain(title) {
        return None;
    }
    let mut labels = Vec::with_capacity(answers.len());
    for (i, line) in answers.iter().enumerate() {
        let label = line.strip_prefix(&format!("  {} (○) ", i + 1))?;
        if !plain(label) || labels.iter().any(|prior| prior == label) {
            return None;
        }
        labels.push(label.to_owned());
    }
    Some((title, labels))
}
