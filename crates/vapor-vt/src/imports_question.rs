// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code's question about a project whose `CLAUDE.md` or rules import a file from another
//! folder. It asks once on each login, before the first prompt, and nobody can work there until
//! it has an answer. The rows are those of Claude Code 2.1.357.

use crate::folder_question::FolderStep;
use crate::resume_question::pointed;
use crate::screen::VtScreen;

const CHOICES: [&str; 2] = [
    "No, disable external imports",
    "Yes, allow external imports",
];

/// The question as it is on the screen, and the answer that Vapor gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportsQuestion {
    pub selected: usize,
    pub accept: usize,
}

impl ImportsQuestion {
    /// The same question with this answer.
    #[must_use]
    pub fn answered(self, allow: bool) -> Self {
        Self {
            accept: usize::from(allow),
            ..self
        }
    }

    /// The next key toward the answer. Read the redrawn screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.accept) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }
}

/// The question that Claude Code waits at, with its own suggestion, no, as the answer. `None`
/// while it draws, and once an editor is on the screen.
#[must_use]
pub fn read_imports_question(screen: &VtScreen) -> Option<ImportsQuestion> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    pointed(&screen.visible_lines(), &CHOICES).map(|selected| ImportsQuestion {
        selected,
        accept: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Claude Code 2.1.357 drew it for a made-up project.
    const AT_40: &[&str] = &[
        "────────────────────────────────────────",
        "  Allow external CLAUDE.md file",
        "  imports?",
        "",
        "  This project's CLAUDE.md or",
        "  .claude/rules imports files outside",
        "  the current working directory. Never",
        "  allow this for third-party",
        "  repositories.",
        "",
        "  External imports:",
        "    /Users/dev/notes/outside.md",
        "",
        "  Important: Only use Claude Code with",
        "  files you trust. Accessing",
        "  untrusted files may pose security",
        "  risks https://code.claude.com/docs/e",
        "  n/security",
        "",
        "  ❯ No, disable external imports",
        "    Yes, allow external imports",
        "",
        "  enter to confirm · esc to disable",
    ];

    fn asks(cols: usize, rows: &[&str]) -> Option<ImportsQuestion> {
        let mut screen = VtScreen::new(rows.len(), cols, 0);
        screen.feed(rows.join("\r\n").as_bytes());
        read_imports_question(&screen)
    }

    #[test]
    fn each_answer_is_reached_from_each_choice() {
        let on_yes: Vec<_> = (AT_40.iter())
            .map(|row| match *row {
                "  ❯ No, disable external imports" => "    No, disable external imports",
                "    Yes, allow external imports" => "  ❯ Yes, allow external imports",
                other => other,
            })
            .collect();
        for (rows, allow, step) in [
            (AT_40, false, FolderStep::Confirm),
            (AT_40, true, FolderStep::MoveDown),
            (&on_yes[..], true, FolderStep::Confirm),
            (&on_yes[..], false, FolderStep::MoveUp),
        ] {
            for cols in [40, 100] {
                let question = asks(cols, rows).unwrap().answered(allow);
                assert_eq!(question.next_step(), step, "allow {allow} at {cols}");
            }
        }
    }

    #[test]
    fn a_conversation_with_the_same_words_is_no_question() {
        let mut quoted = AT_40.to_vec();
        quoted.extend(["", "❯ "]);
        assert_eq!(asks(40, &quoted), None);
        let mut told = AT_40.to_vec();
        told[19] = "    No, disable external imports";
        assert_eq!(asks(40, &told), None);
    }
}
