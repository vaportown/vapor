// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code's question about a folder that `--add-dir` names. A client whose login doesn't
//! trust the folder asks before its first prompt, about one folder at a time. The pointer
//! starts on the no, and a yes counts until that client ends. Seen in 2.1.357.

use crate::folder_question::FolderStep;
use crate::screen::VtScreen;

const POINTER: char = '❯';
const TITLE: &str = "Adding a new directory:";
/// Comes after the folder. The rest of the line can stand on the next row.
const AFTER: &str = "This session hasn't worked";
const NO: &str = "No, start without it";
const YES: &str = "Yes, add it";

/// The question as it is on the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedFolder {
    /// The rows that name the folder. A narrow pane breaks it anywhere.
    rows: Vec<String>,
    on_yes: bool,
}

impl AddedFolder {
    /// The next key toward the yes. Read the redrawn screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        if self.on_yes {
            FolderStep::Confirm
        } else {
            FolderStep::MoveDown
        }
    }

    /// Whether the question is about exactly this folder.
    #[must_use]
    pub fn names(&self, folder: &str) -> bool {
        let rest = self.rows.iter().try_fold(folder, |rest, row| {
            // Nobody sees a space at the end of a row.
            rest.trim_start_matches(' ').strip_prefix(row.as_str())
        });
        rest == Some("")
    }

    /// Whether this is the question `before`, with the pointer moved to the yes.
    #[must_use]
    pub fn moved_from(&self, before: &Self) -> bool {
        self.on_yes && !before.on_yes && self.rows == before.rows
    }
}

/// The question that Claude Code waits at. `None` while it draws, and once an editor is on the
/// screen.
#[must_use]
pub fn read_added_folder(screen: &VtScreen) -> Option<AddedFolder> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read(&screen.visible_lines())
}

fn read(lines: &[String]) -> Option<AddedFolder> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    let title = rows.iter().rposition(|row| *row == TITLE)?;
    let after = title
        + rows[title..]
            .iter()
            .position(|row| row.starts_with(AFTER))?;
    let no = after + rows[after..].iter().position(|row| choice(row) == NO)?;
    if choice(rows.get(no + 1)?) != YES {
        return None;
    }
    // An editor below would have a pointer of its own.
    let mut pointers = (title..rows.len()).filter(|row| rows[*row].contains(POINTER));
    let (Some(pointer), None) = (pointers.next(), pointers.next()) else {
        return None;
    };
    let on_yes = match pointer.checked_sub(no)? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let named = rows[title + 1..after].iter().filter(|row| !row.is_empty());
    let rows: Vec<String> = named.map(|row| (*row).to_owned()).collect();
    (!rows.is_empty()).then_some(AddedFolder { rows, on_yes })
}

/// A choice without the pointer.
fn choice(row: &str) -> &str {
    row.strip_prefix(POINTER).unwrap_or(row).trim_start()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of 2.1.357 in a pane with 50 columns.
    fn asks(folder: &[&str], choices: [&str; 2], below: &str) -> Option<AddedFolder> {
        let mut rows = vec!["────────────", " Adding a new directory:", ""];
        rows.extend(folder);
        rows.extend([
            "",
            " This session hasn't worked here before. Is this",
            " a directory you created or one you trust?",
            " Claude Code'll be able to read, edit, and",
            " execute files here.",
            "",
            " Learn more",
            "",
        ]);
        rows.extend(choices);
        rows.extend(["", " enter to confirm · esc to exit", below]);
        let mut screen = VtScreen::new(30, 50, 0);
        screen.feed(rows.join("\r\n").as_bytes());
        read_added_folder(&screen)
    }

    const ON_NO: [&str; 2] = [" ❯ No, start without it", "   Yes, add it"];
    const ON_YES: [&str; 2] = ["   No, start without it", " ❯ Yes, add it"];

    #[test]
    fn the_folder_and_the_way_to_the_yes_are_read() {
        let first = asks(&[" /work/the library"], ON_NO, "").unwrap();
        assert_eq!(first.next_step(), FolderStep::MoveDown);
        let then = asks(&[" /work/the library"], ON_YES, "").unwrap();
        assert_eq!(then.next_step(), FolderStep::Confirm);
        assert!(then.moved_from(&first) && !first.moved_from(&then));
        let other = asks(&[" /work/docs"], ON_YES, "").unwrap();
        assert!(!other.moved_from(&first));
        for wrong in [
            "/work/the",
            "/work/the library/sub",
            "/work/thelibrary",
            "/the library",
            "",
        ] {
            assert!(!first.names(wrong), "{wrong}");
        }
        assert!(first.names("/work/the library"));
        // A narrow pane breaks the path in a word or at a space.
        for rows in [[" /work/the lib", " rary"], [" /work/the", " library"]] {
            assert!(asks(&rows, ON_NO, "").unwrap().names("/work/the library"));
        }
    }

    #[test]
    fn the_recorded_question_is_read_and_no_other_question_is() {
        use crate::samples::{CLAUDE_ADDED_FOLDER_QUESTION, CLAUDE_FOLDER_QUESTION, FOLDER};
        let shown = |frame: &str| {
            let mut screen = VtScreen::new(40, 120, 0);
            screen.feed(frame.as_bytes());
            read_added_folder(&screen)
        };
        assert!(shown(CLAUDE_ADDED_FOLDER_QUESTION).unwrap().names(FOLDER));
        assert_eq!(shown(CLAUDE_FOLDER_QUESTION), None);
        // The rest of the frame is still to come.
        let (first, _) = CLAUDE_ADDED_FOLDER_QUESTION
            .split_once("Yes, add it")
            .unwrap();
        assert_eq!(shown(first), None);
    }

    #[test]
    fn another_screen_with_the_same_words_is_no_such_question() {
        let folder = [" /work/docs"];
        // An editor below, no pointer, two of them, and other choices.
        assert_eq!(asks(&folder, ON_NO, "❯ "), None);
        for choices in [
            [ON_YES[0], ON_NO[1]],
            [ON_NO[0], ON_YES[1]],
            [ON_NO[0], "   Yes, and trust everything"],
            [" ❯ No, exit", ON_NO[1]],
        ] {
            assert_eq!(asks(&folder, choices, ""), None, "{choices:?}");
        }
        assert_eq!(asks(&[], ON_NO, ""), None);
    }
}
