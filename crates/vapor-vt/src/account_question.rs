//! The questions Claude Code asks before it resumes a conversation another account started.
//!
//! A conversation remembers the account it was started under. Resumed while signed in to a
//! different one, Claude Code asks first, in two steps:
//!
//! 1. [`AccountStage::Owner`]: "This session belongs to another account", with the choices
//!    "Exit Claude Code", "Change login", and "Copy to <account> and continue". The pointer
//!    opens on "Exit Claude Code".
//! 2. [`AccountStage::Copy`]: "Copy this session to <account>?", with "Continue" and
//!    "Go Back". The pointer opens on "Go Back".
//!
//! Continuing copies the conversation to the signed-in account as a branch with a new id,
//! and leaves the original with the account that started it.
//!
//! A reading is structural, like a [`crate::FolderQuestion`]: the question must be the last
//! block on the screen, drawn in full, with exactly one pointer and the client's own
//! choices in their own order. A dialog that is only quoted in a conversation, half drawn,
//! or cut off at the terminal's edge reads as `None`.

use crate::folder_question::FolderStep;
use crate::rows::{indent, reach};
use crate::screen::VtScreen;

const POINTER: &str = "❯ ";
const OWNER_HEADING: &str = "This session belongs to another account";
const OWNER_HINT: &str = "Enter to confirm · Esc to exit";
const OWNER_CHOICES: [&str; 2] = ["Exit Claude Code", "Change login"];
const COPY_PREFIX: &str = "Copy to ";
const COPY_SUFFIX: &str = " and continue";
const CONFIRM_PREFIX: &str = "Copy this session to ";
const CONFIRM_HINT: &str = "Enter to confirm · Esc to cancel";
const CONFIRM_CHOICES: [&str; 2] = ["Continue", "Go Back"];
/// Rows searched above the choices for the dialog's heading.
const HEADING_REACH: usize = 8;
/// Blank rows the client leaves between the choices and the hint, at most.
const GAP_ROWS: usize = 3;

/// Which of the two questions is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountStage {
    /// The conversation belongs to another account: exit, change login, or copy it here.
    Owner,
    /// Confirm copying the conversation to the signed-in account.
    Copy,
}

/// Claude Code's question about resuming another account's conversation, as displayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountQuestion {
    pub stage: AccountStage,
    /// Index of the choice the pointer is on.
    pub selected: usize,
    /// Index of the choice that copies the conversation and goes on.
    pub accept: usize,
    /// How many choices the question offers.
    pub choice_count: usize,
}

impl AccountQuestion {
    /// The next key toward copying the conversation and going on. One key at a time: read
    /// the redrawn screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.accept) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }
}

/// The account question `screen` is waiting on. `None` unless the screen is between frames,
/// drawn at its current width, and ends in one well-formed question.
#[must_use]
pub fn read_account_question(screen: &VtScreen) -> Option<AccountQuestion> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read_account_question_lines(&screen.visible_lines(), screen.cols())
}

/// The account question that `lines`, the whole of a terminal `cols` wide, end in. A row
/// that reaches the last column may have been cut off, and is not read.
#[must_use]
pub fn read_account_question_lines(lines: &[String], cols: usize) -> Option<AccountQuestion> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
    let last = rows.iter().rposition(|row| !row.trim().is_empty())?;
    let stage = match rows[last].trim() {
        OWNER_HINT => AccountStage::Owner,
        CONFIRM_HINT => AccountStage::Copy,
        _ => return None,
    };
    // The choices sit above the hint, past at most a few blank rows, indented past it: the
    // pointer in the hint's column, the other choices two columns further in.
    let pad = indent(rows[last]);
    let mut first = last;
    while first > 0 && last - first < GAP_ROWS && rows[first - 1].trim().is_empty() {
        first -= 1;
    }
    let choices_end = first;
    let mut labels = Vec::new();
    let mut selected = Vec::new();
    while first > 0 {
        let row = rows[first - 1];
        let label = if row.len() > pad && indent(row) == pad && row[pad..].starts_with(POINTER) {
            selected.push(labels.len());
            &row[pad + POINTER.len()..]
        } else if indent(row) == pad + 2 && !row.trim().is_empty() {
            &row[pad + 2..]
        } else {
            break;
        };
        labels.push(label);
        first -= 1;
    }
    labels.reverse();
    let count = labels.len();
    let [chosen] = selected[..] else {
        return None;
    };
    let selected = count - 1 - chosen;
    if first == choices_end || (first..=last).any(|row| reach(rows[row]) >= cols) {
        return None;
    }
    let heading = |matches: &dyn Fn(&str) -> bool| {
        (first.saturating_sub(HEADING_REACH)..first)
            .any(|row| indent(rows[row]) == pad && matches(rows[row].trim()))
    };
    let accept = match stage {
        AccountStage::Owner => {
            let [exit, change, copy] = labels[..] else {
                return None;
            };
            if [exit, change] != OWNER_CHOICES
                || !copy.starts_with(COPY_PREFIX)
                || !copy.ends_with(COPY_SUFFIX)
                || copy.len() <= COPY_PREFIX.len() + COPY_SUFFIX.len()
                || !heading(&|row| row == OWNER_HEADING)
            {
                return None;
            }
            2
        }
        AccountStage::Copy => {
            if labels[..] != CONFIRM_CHOICES
                || !heading(&|row| {
                    row.len() > CONFIRM_PREFIX.len() + 1
                        && row.starts_with(CONFIRM_PREFIX)
                        && row.ends_with('?')
                })
            {
                return None;
            }
            0
        }
    };
    Some(AccountQuestion {
        stage,
        selected,
        accept,
        choice_count: count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{CLAUDE_ACCOUNT_CONFIRM, CLAUDE_ACCOUNT_QUESTION};
    use proptest::prelude::*;

    fn rows(frame: &str) -> Vec<String> {
        frame
            .trim_start_matches("\x1b[2J\x1b[H")
            .split("\r\n")
            .map(str::to_owned)
            .collect()
    }

    fn screen(frame: &str, cols: usize) -> VtScreen {
        let mut screen = VtScreen::new(24, cols, 16);
        screen.feed(frame.as_bytes());
        screen
    }

    #[test]
    fn the_owner_question_opens_on_exit_and_is_answered_by_the_copy_choice() {
        let question = read_account_question(&screen(CLAUDE_ACCOUNT_QUESTION, 80)).unwrap();
        assert_eq!(question.stage, AccountStage::Owner);
        assert_eq!((question.selected, question.accept), (0, 2));
        assert_eq!(question.next_step(), FolderStep::MoveDown);
    }

    #[test]
    fn the_copy_confirmation_opens_on_go_back_and_is_answered_by_continue() {
        let question = read_account_question(&screen(CLAUDE_ACCOUNT_CONFIRM, 80)).unwrap();
        assert_eq!(question.stage, AccountStage::Copy);
        assert_eq!((question.selected, question.accept), (1, 0));
        assert_eq!(question.next_step(), FolderStep::MoveUp);
    }

    #[test]
    fn the_pointer_on_the_copy_choice_confirms() {
        let frame = CLAUDE_ACCOUNT_QUESTION
            .replace("  ❯ Exit Claude Code", "    Exit Claude Code")
            .replace("    Copy to", "  ❯ Copy to");
        let question = read_account_question_lines(&rows(&frame), 80).unwrap();
        assert_eq!(question.next_step(), FolderStep::Confirm);
    }

    #[test]
    fn a_look_alike_is_not_read() {
        for (from, to) in [
            // Another choice in place of copying.
            ("Copy to someone@example.com and continue", "Sign in again"),
            // No account named.
            (
                "Copy to someone@example.com and continue",
                "Copy to  and continue",
            ),
            // No heading.
            ("This session belongs to another account", "Pick one"),
            // Two pointers.
            ("    Change login", "  ❯ Change login"),
            // Something drawn under the hint: the question is not what the screen waits on.
            (
                "Enter to confirm · Esc to exit",
                "Enter to confirm · Esc to exit\r\n❯ typed",
            ),
        ] {
            let frame = CLAUDE_ACCOUNT_QUESTION.replace(from, to);
            assert_ne!(frame, CLAUDE_ACCOUNT_QUESTION, "{from}");
            assert_eq!(read_account_question_lines(&rows(&frame), 80), None, "{to}");
        }
        let frame =
            CLAUDE_ACCOUNT_CONFIRM.replace("Copy this session to", "Delete this session for");
        assert_eq!(read_account_question_lines(&rows(&frame), 80), None);
    }

    #[test]
    fn a_choice_cut_off_at_the_edge_is_not_read() {
        let width = rows(CLAUDE_ACCOUNT_QUESTION)
            .iter()
            .find(|row| row.contains(COPY_PREFIX))
            .map(|row| reach(row))
            .unwrap();
        assert!(read_account_question_lines(&rows(CLAUDE_ACCOUNT_QUESTION), width + 1).is_some());
        assert_eq!(
            read_account_question_lines(&rows(CLAUDE_ACCOUNT_QUESTION), width),
            None
        );
    }

    #[test]
    fn the_folder_question_and_the_limit_menu_are_not_account_questions() {
        for frame in [
            crate::samples::CLAUDE_FOLDER_QUESTION,
            crate::samples::CLAUDE_LIMIT_MENU,
            crate::samples::CLAUDE_IDLE,
        ] {
            assert_eq!(read_account_question(&screen(frame, 80)), None, "{frame}");
        }
    }

    proptest! {
        #[test]
        fn the_reading_does_not_depend_on_how_the_bytes_arrive(
            cuts in proptest::collection::vec(1usize..40, 1..40),
            confirm in any::<bool>(),
        ) {
            let frame = if confirm { CLAUDE_ACCOUNT_CONFIRM } else { CLAUDE_ACCOUNT_QUESTION };
            let whole = read_account_question(&screen(frame, 80));
            let mut pieces = VtScreen::new(24, 80, 16);
            let (mut bytes, mut i) = (frame.as_bytes(), 0);
            while !bytes.is_empty() {
                let n = cuts[i % cuts.len()].min(bytes.len());
                pieces.feed(&bytes[..n]);
                bytes = &bytes[n..];
                i += 1;
            }
            prop_assert_eq!(read_account_question(&pieces), whole);
        }

        #[test]
        fn arbitrary_rows_never_panic(lines in proptest::collection::vec(".{0,90}", 0..30), cols in 1usize..200) {
            let _ = read_account_question_lines(&lines, cols);
        }
    }
}
