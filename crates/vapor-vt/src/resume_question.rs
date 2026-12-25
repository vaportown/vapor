// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code's questions before it opens a long conversation again.
//!
//! On some plans it asks whether to resume the conversation or to start a new one, after a long
//! break or on another model. Another form of the question offers a summary. Nobody has recorded
//! these screens. The choices below are the words of its documentation and of the installed
//! program, so a reading asks only for them, and for one pointer on one of them.

use crate::folder_question::FolderStep;
use crate::rows::{eq_norm_words, strip_prefix_norm_words};
use crate::screen::VtScreen;

const POINTER: char = '❯';

/// The choices of each form, and which one keeps the whole conversation.
const FORMS: [([&str; 2], usize); 2] = [
    (["Resume", "Start a new conversation"], 0),
    (["Resume from summary", "Resume full session as-is"], 1),
];

/// A description can stand below a choice.
const ROWS_BETWEEN: usize = 4;

/// The question as it is on the screen: which choice the pointer is on, and which one opens the
/// same conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeQuestion {
    pub selected: usize,
    pub accept: usize,
}

impl ResumeQuestion {
    /// The next key toward opening the same conversation. Read the redrawn screen before asking
    /// again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.accept) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }
}

/// The question that Claude Code waits at. `None` while it draws, and once an editor is on the
/// screen.
#[must_use]
pub fn read_resume_question(screen: &VtScreen) -> Option<ResumeQuestion> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read(&screen.visible_lines())
}

fn read(lines: &[String]) -> Option<ResumeQuestion> {
    FORMS.iter().find_map(|(choices, accept)| {
        pointed(lines, choices).map(|selected| ResumeQuestion {
            selected,
            accept: *accept,
        })
    })
}

/// Which of two choices the pointer is on.
pub(crate) fn pointed(lines: &[String], choices: &[&str; 2]) -> Option<usize> {
    let first = lines.iter().rposition(|line| is_choice(line, choices[0]))?;
    let mut below = lines[first + 1..].iter().take(ROWS_BETWEEN);
    let second = first + 1 + below.position(|line| is_choice(line, choices[1]))?;
    // An editor below would have a pointer of its own.
    let mut pointers = (first..lines.len()).filter(|row| lines[*row].contains(POINTER));
    let (Some(pointer), None) = (pointers.next(), pointers.next()) else {
        return None;
    };
    [first, second].iter().position(|row| *row == pointer)
}

/// Whether a row is this choice, with or without the pointer and a number. One word alone is too
/// common to have more words after it.
fn is_choice(row: &str, choice: &str) -> bool {
    let row = row.trim();
    let row = row.strip_prefix(POINTER).unwrap_or(row).trim_start();
    let label = row
        .split_once(". ")
        .filter(|(number, _)| number.parse::<u8>().is_ok())
        .map_or(row, |(_, label)| label.trim_start());
    if choice.contains(' ') {
        strip_prefix_norm_words(label, choice).is_some()
    } else {
        eq_norm_words(label, choice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(rows: &[&str]) -> Option<ResumeQuestion> {
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(rows.join("\r\n").as_bytes());
        read_resume_question(&screen)
    }

    #[test]
    fn the_same_conversation_goes_on_in_either_form() {
        let long = |first: &str, second: &str| {
            asks(&[
                "❯ is the app ready?",
                "────────────────────────────────",
                " Resume this conversation?",
                "",
                " This conversation has been inactive for 5h and is 420k tokens long.",
                "",
                first,
                second,
                "      Claude can look this one up if you refer to it later",
                "",
                " Enter to confirm · Esc to cancel",
            ])
            .map(|question| question.next_step())
        };
        for (first, second, step) in [
            (
                " ❯ 1. Resume",
                "   2. Start a new conversation",
                FolderStep::Confirm,
            ),
            (
                "   1. Resume",
                " ❯ 2. Start a new conversation",
                FolderStep::MoveUp,
            ),
            (
                "  ❯ Resume",
                "    Start a new conversation",
                FolderStep::Confirm,
            ),
        ] {
            assert_eq!(long(first, second), Some(step), "{first}, {second}");
        }
        for (first, second) in [
            ("   1. Resume", "   2. Start a new conversation"),
            (" ❯ 1. Resume", " ❯ 2. Start a new conversation"),
            (" ❯ 1. Resume later", "   2. Start a new conversation"),
            (" ❯ 1. Resume", "   2. Delete the conversation"),
        ] {
            assert_eq!(long(first, second), None, "{first}, {second}");
        }

        let summary = |pointer: usize| {
            let choices = [
                "Resume from summary (instant, recommended)",
                "Resume full session as-is",
                "Don't ask again",
            ];
            let row = |(at, choice)| format!(" {} {choice}", if at == pointer { '❯' } else { ' ' });
            let rows: Vec<String> = choices.into_iter().enumerate().map(row).collect();
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            asks(&rows).map(|question| question.next_step())
        };
        assert_eq!(summary(0), Some(FolderStep::MoveDown));
        assert_eq!(summary(1), Some(FolderStep::Confirm));
        assert_eq!(summary(2), None);
    }

    #[test]
    fn an_editor_below_the_same_words_is_no_question() {
        let quoted = [" ❯ 1. Resume", "   2. Start a new conversation", "", "❯ "];
        assert_eq!(asks(&quoted), None);
    }
}
