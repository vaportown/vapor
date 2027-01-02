// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The question a provider client asks at launch before it works in a folder.
//!
//! Claude Code, Codex and Antigravity each draw it differently, and each layout has its own
//! reader. What an answer needs is the same for all three: how many choices there are, the
//! one that grants access, the one the pointer is on, the folder the question names, and the
//! repository that the answer covers with it. In a subfolder and in a worktree, Claude Code
//! and Codex save the answer for the whole repository.
//!
//! A reading is structural. The question must be what the terminal is waiting on: the last
//! block on the screen, drawn in full, with exactly one pointer and an accepting choice in
//! the client's own narrow wording. A question that is only quoted in a conversation, a
//! dialog that grants more (bypassing permissions, approving an MCP server or managed
//! settings, trusting every subfolder), and a screen that is half drawn or cut off all read
//! as `None`.
//!
//! # Answering
//!
//! [`FolderQuestion::next_step`] names one key. Current Claude Code opens with the pointer
//! on "No, exit", so accepting is an arrow key and then Enter; Codex and Antigravity open on
//! the accepting choice. The caller sends that one key, waits for the screen to change, and
//! reads again: Enter is only ever offered while the pointer is drawn on the accepting
//! choice, and a digit is never offered. Because a reading is a plain value, a caller can
//! act once per distinct reading and so never repeats a key the client has not drawn yet.
//!
//! Before answering, check [`FolderQuestion::names_only`] against the folder the session
//! was started in and the repositories it may answer for.

use std::path::Path;

use crate::classify::ProviderKind;
use crate::screen::VtScreen;
use crate::{antigravity_screen, claude_screen, codex_screen};

/// A client's question about working in a folder, as currently displayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderQuestion {
    /// The client whose layout was read.
    pub provider: ProviderKind,
    /// The folder the client works in, as the question names it. Claude Code names only the
    /// repository's root when the folder lies below that root, and a short terminal can make
    /// Codex drop the folder. Codex names are stored without whitespace and may be shortened
    /// with an ellipsis: compare them with [`FolderQuestion::names_only`].
    pub folder: Option<String>,
    /// The root of the repository that the answer covers, when it covers more than the
    /// folder: below a repository's root, and in a worktree, whose root can lie anywhere.
    pub repository: Option<String>,
    /// Index of the choice the pointer is on.
    pub selected: usize,
    /// Index of the choice that accepts.
    pub accept: usize,
    /// How many choices the question offers.
    pub choice_count: usize,
}

/// One key toward the intended choice in a launch menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderStep {
    /// The pointer is on the accepting choice: Enter answers.
    Confirm,
    /// Move the pointer one row down, toward the accepting choice.
    MoveDown,
    /// Move the pointer one row up, toward the accepting choice.
    MoveUp,
    /// Move from Previous to Done on Antigravity's setup screen.
    MoveRight,
}

impl FolderStep {
    /// The bytes of this key in normal cursor-key mode: carriage return, or the CSI arrow.
    #[must_use]
    pub const fn key_bytes(self) -> &'static [u8] {
        match self {
            Self::Confirm => b"\r",
            Self::MoveDown => b"\x1b[B",
            Self::MoveUp => b"\x1b[A",
            Self::MoveRight => b"\x1b[C",
        }
    }
}

impl FolderQuestion {
    /// The next key toward accepting the question. One key at a time: read the redrawn
    /// screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.accept) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }

    /// Whether an answer covers nothing past `folders` and `repositories`. `None` when the
    /// question names nothing, which leaves it unverified.
    ///
    /// `folders` is the folder the session was started in, in each spelling the client may
    /// print (as given and resolved, such as `/tmp/x` and `/private/tmp/x`), and
    /// `repositories` the roots the session may answer for. A question that names a root and
    /// no folder is about a folder below that root, so it has to be above the session's own.
    /// A trailing slash is ignored. Claude Code and Antigravity names are compared exactly;
    /// Codex names are compared without whitespace. A folder's may be shortened in the
    /// middle, a root's not.
    #[must_use]
    pub fn names_only<S: AsRef<str>>(&self, folders: &[S], repositories: &[S]) -> Option<bool> {
        if self.folder.is_none() && self.repository.is_none() {
            return None;
        }
        let shows = |name: &str, folder: &S| match self.provider {
            ProviderKind::Grok => false,
            ProviderKind::Codex => codex_shows(name, folder.as_ref()),
            ProviderKind::ClaudeCode | ProviderKind::Antigravity => {
                name.trim_end_matches('/') == folder.as_ref().trim_end_matches('/')
            }
        };
        let holds_the_session = |root: &S| {
            folders
                .iter()
                .any(|folder| Path::new(folder.as_ref()).starts_with(root.as_ref()))
        };
        let own = self
            .folder
            .as_deref()
            .is_none_or(|name| folders.iter().any(|folder| shows(name, folder)));
        let covered = self.repository.as_deref().is_none_or(|name| {
            repositories
                .iter()
                .any(|root| shows(name, root) && (self.folder.is_some() || holds_the_session(root)))
                && !name.contains('…')
        });
        Some(own && covered)
    }
}

/// Whether `shown`, a name as Codex displays it without whitespace, is `folder`. Codex
/// shortens a name that has no room to its first folders, an ellipsis and its last ones.
fn codex_shows(shown: &str, folder: &str) -> bool {
    let folder: String = folder.chars().filter(|c| !c.is_whitespace()).collect();
    let (shown, folder) = (shown.trim_end_matches('/'), folder.trim_end_matches('/'));
    if shown == folder {
        return true;
    }
    shown.split_once('…').is_some_and(|(first, last)| {
        first.ends_with('/')
            && last.starts_with('/')
            && !last.contains('…')
            && folder.len() > first.len() + last.len()
            && folder.starts_with(first)
            && folder.ends_with(last)
    })
}

/// The folder question `screen` is waiting on, in `provider`'s layout.
///
/// `None` unless the screen ends in exactly one well-formed, fully drawn folder question.
/// Besides what [`read_folder_question_lines`] checks, the screen must be between frames
/// ([`VtScreen::frame_complete`]) and drawn at its current width
/// ([`VtScreen::drawn_since_resize`]): after a resize the grid holds rows cut to the new
/// width, not ones the client drew for it, so nothing is read until the client draws again.
#[must_use]
pub fn read_folder_question(provider: ProviderKind, screen: &VtScreen) -> Option<FolderQuestion> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read(provider, &screen.visible_lines(), Some(screen.cols()))
}

/// The folder question that `lines`, the whole of a terminal `cols` wide, are waiting on,
/// in `provider`'s layout. A choice, a hint or a folder name that reaches the last column
/// may have been cut off, and is not read.
#[must_use]
pub fn read_folder_question_lines(
    provider: ProviderKind,
    lines: &[String],
    cols: usize,
) -> Option<FolderQuestion> {
    read(provider, lines, Some(cols))
}

/// A clipped menu can show a trust choice without the folder it covers.
/// This can request a larger redraw. Only a complete folder question can
/// supply a key or a path to check.
#[must_use]
pub fn has_trust_choice(provider: ProviderKind, lines: &[String]) -> bool {
    use crate::rows::{eq_norm_words, menu_option};
    lines
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(8)
        .filter_map(|line| menu_option(line))
        .any(|choice| match provider {
            ProviderKind::ClaudeCode => {
                eq_norm_words(choice.label, claude_screen::ACCEPT_LABEL)
                    || eq_norm_words(choice.label, claude_screen::ACCEPT_REPOSITORY)
            }
            ProviderKind::Codex => eq_norm_words(choice.label, codex_screen::ACCEPT_LABEL),
            ProviderKind::Grok => false,
            ProviderKind::Antigravity => eq_norm_words(choice.label, antigravity_screen::ACCEPT),
        })
}

/// Whether a client asks about trust and offers to go on without it: Claude Code about a
/// repository or its settings after an earlier yes, and Codex about a folder it was told not
/// to trust. No reader above names these questions, and the screen after them doesn't show
/// what the person said.
#[must_use]
pub fn trust_can_be_declined(provider: ProviderKind, lines: &[String]) -> bool {
    let declining = match provider {
        ProviderKind::ClaudeCode => "No, continue",
        ProviderKind::Codex => "Open restricted",
        ProviderKind::Antigravity | ProviderKind::Grok => return false,
    };
    lines.iter().any(|row| {
        let choice = row.trim_start().trim_start_matches(['❯', '›']).trim_start();
        let label = choice
            .split_once(". ")
            .filter(|(number, _)| number.bytes().all(|b| b.is_ascii_digit()))
            .map_or(choice, |(_, label)| label);
        label.starts_with(declining)
    })
}

/// The folder question on a terminal `columns` wide, or of unknown width. A reading without
/// the width cannot tell whether a row reaches the last column.
pub(crate) fn read(
    provider: ProviderKind,
    lines: &[String],
    columns: Option<usize>,
) -> Option<FolderQuestion> {
    match provider {
        ProviderKind::ClaudeCode => {
            let question = claude_screen::folder_question(lines, columns)?;
            Some(FolderQuestion {
                provider,
                folder: question.folder,
                repository: question.repository,
                selected: question.selected,
                accept: question.accept,
                choice_count: 2,
            })
        }
        ProviderKind::Codex => {
            let question = codex_screen::folder_question(lines)?;
            Some(FolderQuestion {
                provider,
                folder: question.own,
                repository: question.root,
                selected: question.selected,
                accept: question.accept,
                choice_count: question.choice_count,
            })
        }
        ProviderKind::Grok => None,
        ProviderKind::Antigravity => {
            let question = antigravity_screen::folder_question(lines, columns)?;
            Some(FolderQuestion {
                provider,
                folder: Some(question.folder),
                repository: None,
                selected: question.selected,
                accept: antigravity_screen::FOLDER_ACCEPT,
                choice_count: 2,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(provider: ProviderKind, selected: usize, accept: usize) -> FolderQuestion {
        FolderQuestion {
            provider,
            folder: None,
            repository: None,
            selected,
            accept,
            choice_count: 2,
        }
    }

    #[test]
    fn accepting_moves_the_pointer_before_it_confirms() {
        // Claude Code focuses its declining choice: one arrow, then Enter.
        let focused_no = asked(ProviderKind::ClaudeCode, 0, 1);
        assert_eq!(focused_no.next_step(), FolderStep::MoveDown);
        assert_eq!(focused_no.next_step().key_bytes(), b"\x1b[B");
        let focused_yes = asked(ProviderKind::ClaudeCode, 1, 1);
        assert_eq!(focused_yes.next_step(), FolderStep::Confirm);
        assert_eq!(focused_yes.next_step().key_bytes(), b"\r");
        // Codex and Antigravity focus the accepting choice. Moved off it, the way back is up.
        let below = asked(ProviderKind::Codex, 1, 0);
        assert_eq!(below.next_step(), FolderStep::MoveUp);
        assert_eq!(below.next_step().key_bytes(), b"\x1b[A");
        assert_eq!(
            asked(ProviderKind::Antigravity, 0, 0).next_step(),
            FolderStep::Confirm
        );
    }

    #[test]
    fn every_folder_a_question_shows_has_to_be_one_the_session_may_accept() {
        let mut question = asked(ProviderKind::ClaudeCode, 0, 1);
        assert_eq!(question.names_only(&["/work/app"], &["/work"]), None);
        question.folder = Some("/work/app".into());
        assert_eq!(question.names_only(&["/work/app"], &[]), Some(true));
        assert_eq!(question.names_only(&["/work/app/"], &[]), Some(true));
        assert_eq!(
            question.names_only(&["/private/work/app", "/work/app"], &[]),
            Some(true)
        );
        assert_eq!(question.names_only(&["/work/other"], &[]), Some(false));
        assert_eq!(question.names_only::<&str>(&[], &[]), Some(false));
        // A repository the session may answer for is not the folder it works in.
        assert_eq!(
            question.names_only(&["/work/other"], &["/work/app"]),
            Some(false)
        );
        // A space within Claude's reconstructed path distinguishes two folders.
        question.folder = Some("/work/alongname/app".into());
        assert_eq!(
            question.names_only(&["/work/a long name/app"], &[]),
            Some(false)
        );

        // Codex names the repository its answer is saved for. Both names have to fit.
        question.provider = ProviderKind::Codex;
        question.folder = Some("/work/app/pkg".into());
        question.repository = Some("/work/app".into());
        assert_eq!(
            question.names_only(&["/work/app/pkg"], &["/work/app"]),
            Some(true)
        );
        assert_eq!(question.names_only(&["/work/app/pkg"], &[]), Some(false));
        assert_eq!(
            question.names_only(&["/work/app"], &["/work/app"]),
            Some(false)
        );
        // A short terminal drops the session's own folder and keeps the repository.
        question.folder = None;
        assert_eq!(
            question.names_only(&["/work/app/pkg"], &["/work/app"]),
            Some(true)
        );
        assert_eq!(
            question.names_only(&["/work/app/pkg"], &["/work/other"]),
            Some(false)
        );
        // One that Codex shortened could be another repository's. Its own folder the session
        // knows.
        question.folder = Some("/work/…/app/pkg".into());
        assert_eq!(
            question.names_only(&["/work/code/app/pkg"], &["/work/code/app"]),
            Some(false)
        );
        question.repository = Some("/work/code/app".into());
        assert_eq!(
            question.names_only(&["/work/code/app/pkg"], &["/work/code/app"]),
            Some(true)
        );
        question.repository = Some("/work/…/app".into());
        assert_eq!(
            question.names_only(&["/work/code/app/pkg"], &["/work/code/app"]),
            Some(false)
        );
        // Codex shows a name without its whitespace.
        question.folder = Some("/work/alongname/app".into());
        question.repository = None;
        assert_eq!(
            question.names_only(&["/work/a long name/app"], &[]),
            Some(true)
        );
    }

    #[test]
    fn a_question_about_trust_that_can_be_declined_is_known_by_its_choice() {
        let declinable = |provider, row: &str| trust_can_be_declined(provider, &[row.to_owned()]);
        for row in [
            " ❯ No, continue without trusting the repository",
            "   No, continue without its permissions",
            "   No, continue without this folder's plugins and agent hooks",
        ] {
            assert!(declinable(ProviderKind::ClaudeCode, row), "{row}");
            assert!(!declinable(ProviderKind::Codex, row), "{row}");
        }
        for row in ["› 1. Open restricted", "  2. Open restricted"] {
            assert!(declinable(ProviderKind::Codex, row), "{row}");
            assert!(!declinable(ProviderKind::ClaudeCode, row), "{row}");
        }
        for provider in [
            ProviderKind::ClaudeCode,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            for row in ["", " ❯ No, exit", "› 1. Trust and continue", "  2. Quit"] {
                assert!(!declinable(provider, row), "{row}");
            }
        }
    }

    #[test]
    fn a_root_that_is_not_above_the_session_needs_the_sessions_folder_beside_it() {
        for provider in [ProviderKind::ClaudeCode, ProviderKind::Codex] {
            let mut question = asked(provider, 0, 1);
            question.repository = Some("/work/app".into());
            // Below the root the client names the root alone.
            assert_eq!(
                question.names_only(&["/work/app/pkg"], &["/work/app"]),
                Some(true)
            );
            // A worktree lies somewhere else. Then the question has to name it.
            for elsewhere in ["/trees/one", "/work/app-two"] {
                question.folder = None;
                assert_eq!(
                    question.names_only(&[elsewhere], &["/work/app"]),
                    Some(false)
                );
                question.folder = Some(elsewhere.into());
                assert_eq!(
                    question.names_only(&[elsewhere], &["/work/app"]),
                    Some(true)
                );
                question.folder = Some("/trees/another".into());
                assert_eq!(
                    question.names_only(&[elsewhere], &["/work/app"]),
                    Some(false)
                );
            }
        }
    }

    #[test]
    fn a_shortened_name_fits_only_a_folder_with_its_first_and_last_parts() {
        let shown = "/Volumes/work/…/checkouts/app";
        for folder in [
            "/Volumes/work/code/checkouts/app",
            "/Volumes/work/a/b/c/checkouts/app/",
            "/Volumes/work/with space/checkouts/app",
        ] {
            assert!(codex_shows(shown, folder), "{folder}");
        }
        for folder in [
            "/Volumes/work/checkouts/app",
            "/Volumes/other/code/checkouts/app",
            "/Volumes/work/code/checkouts/other",
            "/Volumes/work/code/checkouts/app/pkg",
            "/Volumes/work/code/more-checkouts/app",
        ] {
            assert!(!codex_shows(shown, folder), "{folder}");
        }
        // Only the client's own shortening is read: whole folders left out of the middle.
        for shown in [
            "/Volumes/wo…uts/app",
            "…/checkouts/app",
            "/Volumes/work/…",
            "/a/…/b/…/c",
        ] {
            assert!(
                !codex_shows(shown, "/Volumes/work/code/checkouts/app"),
                "{shown}"
            );
            assert!(!codex_shows(shown, "/a/x/b/y/c"), "{shown}");
        }
        // A folder really named with an ellipsis is itself.
        assert!(codex_shows("/work/to…do", "/work/to…do"));
    }

    fn drawn(screen: &mut VtScreen, accept: &str) {
        let rule = "─".repeat(80);
        let rows = [
            "",
            &rule,
            " Accessing workspace:",
            "",
            " /work/app",
            "",
            " Trusting this folder loads .claude/settings.json.",
            "",
            " ❯ No, exit",
            &format!("   {accept}"),
        ];
        screen.feed(format!("\x1b[H\x1b[2J{}", rows.join("\r\n")).as_bytes());
    }

    const CLAUDE_ACCEPT: &str = "Yes, I trust this folder";

    #[test]
    // [approvals.judge]
    fn a_clipped_launch_menu_can_request_space_but_has_no_answer() {
        use crate::samples::{
            ANTIGRAVITY_FOLDER_QUESTION, CLAUDE_FOLDER_QUESTION, CODEX_FOLDER_QUESTION, FOLDER,
        };
        for (provider, frame) in [
            (ProviderKind::ClaudeCode, CLAUDE_FOLDER_QUESTION),
            (ProviderKind::Codex, CODEX_FOLDER_QUESTION),
            (ProviderKind::Antigravity, ANTIGRAVITY_FOLDER_QUESTION),
        ] {
            let mut screen = VtScreen::new(24, 80, 0);
            let clipped = match provider {
                ProviderKind::Codex => frame.replace(FOLDER, ""),
                ProviderKind::ClaudeCode => frame.replace(FOLDER, &format!("/{}", "a".repeat(78))),
                ProviderKind::Grok => unreachable!("no folder dialog"),
                ProviderKind::Antigravity => frame.replace(FOLDER, &format!("/{}", "a".repeat(79))),
            };
            screen.feed(clipped.as_bytes());
            assert!(
                has_trust_choice(provider, &screen.visible_lines()),
                "{provider:?}"
            );
            let named =
                read_folder_question(provider, &screen).and_then(|q| q.folder.or(q.repository));
            assert_eq!(named, None, "{provider:?}");
            assert!(!has_trust_choice(
                provider,
                &["Trust this folder?".into(), "> Yes".into()]
            ));
        }
    }

    #[test]
    fn after_a_resize_nothing_is_read_until_the_client_draws_again() {
        let read = |screen: &VtScreen| read_folder_question(ProviderKind::ClaudeCode, screen);
        let mut screen = VtScreen::new(12, 120, 0);
        drawn(&mut screen, CLAUDE_ACCEPT);
        assert!(read(&screen).is_some());
        screen.resize(12, 120);
        assert!(read(&screen).is_some(), "the same size");
        // More or fewer rows cut no row short.
        screen.resize(14, 120);
        assert!(read(&screen).is_some(), "taller");
        screen.resize(14, 100);
        assert!(
            read_folder_question_lines(ProviderKind::ClaudeCode, &screen.visible_lines(), 100)
                .is_some()
        );
        assert_eq!(read(&screen), None);
        screen.feed(b"");
        assert_eq!(read(&screen), None);
        screen.feed(b"\x1b[?25h");
        assert_eq!(read(&screen), None);
        // A change of height keeps the rows unread.
        screen.resize(13, 100);
        assert_eq!(read(&screen), None);
        drawn(&mut screen, CLAUDE_ACCEPT);
        assert!(read(&screen).is_some());

        // The grid cuts rows and does not re-wrap them. Cut to 28 columns, a wider choice
        // reads as the client's own label.
        let mut screen = VtScreen::new(12, 120, 0);
        drawn(&mut screen, "Yes, I trust this folder and every subfolder");
        assert_eq!(read(&screen), None);
        screen.resize(12, 28);
        let cut = read_folder_question_lines(ProviderKind::ClaudeCode, &screen.visible_lines(), 28)
            .expect("the cut rows");
        assert_eq!((cut.selected, cut.accept), (0, 1));
        assert_eq!(read(&screen), None);
    }

    #[test]
    fn nothing_is_read_inside_a_frame_the_client_is_still_drawing() {
        let read = |screen: &VtScreen| read_folder_question(ProviderKind::ClaudeCode, screen);
        let mut screen = VtScreen::new(12, 120, 0);
        screen.feed(b"\x1b[?2026h");
        drawn(&mut screen, CLAUDE_ACCEPT);
        assert_eq!(read(&screen), None, "inside a synchronized update");
        screen.feed(b"\x1b[?2026l");
        assert!(read(&screen).is_some());
        // An escape sequence or a character cut off by the end of a read.
        screen.feed(b"\x1b[");
        assert_eq!(read(&screen), None);
        screen.feed(b"m");
        assert!(read(&screen).is_some());
        screen.feed(&"❯".as_bytes()[..1]);
        assert_eq!(read(&screen), None);
    }
}
