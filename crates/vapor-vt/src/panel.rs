// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The title of the panel or dialog that stands in place of Claude Code's editor.
//!
//! About many of them Claude Code reports only that a dialog is open. It draws them all with a
//! rule from the left edge and the title right under it. Above a panel that the person opened, it
//! also says when work waits:
//!
//! ```text
//! Background update waiting while this panel is open
//! ▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
//!   Settings  Status   Config   Usage   Stats
//!
//!   Version: 2.1.358
//! ```

use crate::approval::may_wrap_into;
use crate::claude_screen::{composer, composer_bounds};
use crate::rows::{above_title_rule, is_blank, is_frame_rule, starts_with_ci};
use crate::side_question::claude_side_question_open;

/// The most rows that a narrow terminal wraps a title into.
const TITLE_ROWS: usize = 4;

/// What has the keyboard instead of Claude Code's editor, by its title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudePanel {
    /// The person opened it, and work waits behind it. Esc closes it and answers nothing.
    Opened(String),
    /// Any other panel or dialog. Esc can be an answer here.
    Titled(String),
}

/// What `lines`, the whole of a terminal `cols` wide, show in place of Claude Code's editor.
///
/// The last rule that starts at the left edge is the dialog's. Its title is indented by two
/// spaces, and tabs can follow. The requests that Claude Code names itself are indented by one.
/// A title that is a command keeps only the command, so the words of a side question stay out.
#[must_use]
pub fn claude_panel(lines: &[String], cols: usize) -> Option<ClaudePanel> {
    let lines = above_title_rule(lines);
    if claude_side_question_open(lines) {
        return Some(ClaudePanel::Opened("/btw".to_owned()));
    }
    // What the conversation quotes has the editor under it.
    if composer(lines).is_some() {
        return None;
    }
    let rule = lines.iter().rposition(|row| {
        ['▔', '─']
            .iter()
            .any(|glyph| is_frame_rule(row.trim_end(), *glyph))
    })?;
    let below = &lines[rule + 1..];
    let title = title(below, cols)?;
    if lines[rule].starts_with('▔') {
        let waits = lines[..rule].last().is_some_and(|row| says_work_waits(row));
        return Some(if waits {
            ClaudePanel::Opened(title)
        } else {
            ClaudePanel::Titled(title)
        });
    }
    // The editor has such a rule under its draft, and the person's status line can follow. The
    // transcript has one above its footer, the last row.
    let editor = composer_bounds(lines).is_some_and(|(top, bottom, _)| {
        let draft = lines[top + 1].trim_start();
        bottom == rule && draft.starts_with(['❯', '>', '!', '#'])
    });
    let mut after = below.iter().skip_while(|row| !is_blank(row));
    (!editor && after.any(|row| !is_blank(row))).then_some(ClaudePanel::Titled(title))
}

/// The title that `below`, the rows under the rule, begin with.
fn title(below: &[String], cols: usize) -> Option<String> {
    let first = title_row(below.first()?)?;
    if let Some((title, _tabs)) = first.split_once("  ") {
        return Some(title.to_owned());
    }
    if first.starts_with('/') {
        return first.split_whitespace().next().map(str::to_owned);
    }
    let mut title = first.to_owned();
    for rows in below.windows(2).take(TITLE_ROWS - 1) {
        // Some titles have their description in the next row.
        let more = title_row(&rows[1]).filter(|_| may_wrap_into(&rows[0], &rows[1], cols));
        let Some(more) = more else { break };
        title.push(' ');
        title.push_str(more);
    }
    Some(title)
}

/// The words of a row that can belong to a title. Signs begin the rows of a status or a list.
fn title_row(row: &str) -> Option<&str> {
    let words = row.strip_prefix("  ")?.trim_end();
    words
        .starts_with(|ch: char| ch == '/' || ch.is_alphanumeric())
        .then_some(words)
}

/// Whether `row` is Claude Code's `3 background updates waiting while this panel is open`. A
/// narrow terminal cuts it.
fn says_work_waits(row: &str) -> bool {
    let row = row.trim_end();
    let words = match row.split_once(' ') {
        Some((count, words)) if count.parse::<u32>().is_ok() => words,
        _ => row,
    };
    [
        "Background update waiting while this panel is open",
        "Background updates waiting while this panel is open",
    ]
    .iter()
    .any(|line| match words.strip_suffix('…') {
        Some(cut) => starts_with_ci(cut, "Background update") && starts_with_ci(line, cut),
        None => words.eq_ignore_ascii_case(line),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    const TALK: [&str; 4] = ["❯ Check the parser.", "", "⏺ It accepts an empty list.", ""];
    const WAITS: &str = "Background update waiting while this panel is open";
    const PANEL: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";
    const DIALOG: &str = "────────────────────────────────────────";

    /// `more` under a conversation.
    fn screen(more: &[&str]) -> Vec<String> {
        TALK.iter().chain(more).map(|row| (*row).into()).collect()
    }

    fn opened(title: &str) -> Option<ClaudePanel> {
        Some(ClaudePanel::Opened(title.into()))
    }

    fn titled(title: &str) -> Option<ClaudePanel> {
        Some(ClaudePanel::Titled(title.into()))
    }

    /// The panels as Claude Code 2.1.358 draws them, with other words.
    #[test]
    fn a_panel_that_work_waits_for_has_its_title() {
        let several = "12 background updates waiting while this panel is open";
        for (cols, above, below, title) in [
            (
                100,
                WAITS,
                &[
                    "  Settings  Status   Config   Usage   Stats",
                    "",
                    "  Version: 2.1.358",
                    "",
                    "  ←/→ to switch · esc to close",
                ][..],
                "Settings",
            ),
            // A narrow terminal cuts the line above the panel and wraps the tabs.
            (
                40,
                "Background update waiting while this pa…",
                &[
                    "  Settings  Status   Config   Usage",
                    "            Stats",
                    "",
                    "  ←/→ to switch · esc to close",
                ],
                "Settings",
            ),
            (
                40,
                "2 background updates waiting while this…",
                &[
                    "  Permissions  Recently blocked",
                    "               Allow   Ask   Deny",
                    "               Auto mode   Workspace",
                    "",
                    "  Nothing was blocked.",
                ],
                "Permissions",
            ),
            // The description of some comes right under the title, also in a narrow terminal.
            (
                40,
                several,
                &[
                    "  Theme",
                    "  Choose the text style that looks",
                    "  best with your terminal",
                    "",
                    "      Auto (match terminal)",
                    "  ❯ ✔ Dark mode",
                    "      Light mode",
                    "",
                    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
                    " 1  function sample() {",
                    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
                    "",
                    "  enter to select · esc to cancel",
                ],
                "Theme",
            ),
            (
                40,
                WAITS,
                &[
                    "  Select model",
                    "  Your pick is the default for new",
                    "  sessions. For other models, use",
                    "  --model.",
                    "",
                    "  ❯ 1. Default        ✔  Use the",
                ],
                "Select model",
            ),
            (
                100,
                WAITS,
                &[
                    "  Effort",
                    "",
                    "                 ────────────▲────────────",
                    "                 low      medium      high",
                ],
                "Effort",
            ),
            // A short terminal ends after the title.
            (
                60,
                several,
                &["  Add directory to workspace"],
                "Add directory to workspace",
            ),
        ] {
            let mut rows = vec!["", above, PANEL];
            rows.extend(below);
            assert_eq!(
                claude_panel(&screen(&rows), cols),
                opened(title),
                "{rows:#?}"
            );
            // Without that line nobody knows whether Esc only closes it.
            rows[1] = "";
            assert_eq!(
                claude_panel(&screen(&rows), cols),
                titled(title),
                "{rows:#?}"
            );
        }
    }

    /// The question of the person stays in the terminal.
    #[test]
    fn a_side_question_is_known_by_its_command_alone() {
        for (question, keys) in [
            ("  /btw Which input failed?", "  c to copy · esc to close"),
            ("  (+12 earlier /btw)\n  /btw Which next?", "  esc to close"),
        ] {
            for above in ["", WAITS] {
                let mut rows = vec![above, PANEL];
                rows.extend(question.lines());
                rows.extend(["", "    The empty one.", "", keys]);
                assert_eq!(
                    claude_panel(&screen(&rows), 100),
                    opened("/btw"),
                    "{rows:#?}"
                );
                // The keys can be off the screen.
                rows.truncate(rows.len() - 2);
                let cut = claude_panel(&screen(&rows), 100);
                let words = format!("{cut:?}");
                assert!(!words.contains("Which"), "{words}");
            }
        }
    }

    /// Claude Code opens these itself, and Esc can refuse what they ask.
    #[test]
    fn a_dialog_of_the_client_has_its_title() {
        let auto_mode = [
            "",
            "  Its safety check runs on a server that this session can't reach.",
            "",
            "  enter to stay in auto mode · esc to cancel",
        ];
        for (cols, head, title) in [
            (
                80,
                &["  Auto mode can't check actions in this session"][..],
                "Auto mode can't check actions in this session",
            ),
            (
                40,
                &["  Auto mode can't check actions in", "  this session"],
                "Auto mode can't check actions in this session",
            ),
            (
                40,
                &["  New MCP server found in this", "  project: sample"],
                "New MCP server found in this project: sample",
            ),
            (100, &["  Settings Error"], "Settings Error"),
        ] {
            for above in ["", WAITS] {
                let rows = [&[above, DIALOG], head, &auto_mode].concat();
                assert_eq!(
                    claude_panel(&screen(&rows), cols),
                    titled(title),
                    "{rows:#?}"
                );
            }
        }
        // The question about another account has the rule of a panel.
        for frame in [
            samples::CLAUDE_ACCOUNT_COPY_QUESTION,
            samples::CLAUDE_ACCOUNT_COPY_CONFIRM,
        ] {
            let rows: Vec<_> = frame["\x1b[2J\x1b[H".len()..]
                .split("\r\n")
                .map(str::to_owned)
                .collect();
            assert!(
                matches!(claude_panel(&rows, 80), Some(ClaudePanel::Titled(_))),
                "{rows:#?}"
            );
        }
    }

    #[test]
    fn work_waits_only_where_claude_code_says_so() {
        for (above, waits) in [
            (WAITS, true),
            (
                "3 background updates waiting while this panel is open",
                true,
            ),
            ("Background update waiting whi…", true),
            ("Background update…", true),
            ("Background…", false),
            ("Background update waiting", false),
            (
                "Background update installed while this panel is open",
                false,
            ),
            ("Background update finished whi…", false),
            (" Background update waiting while this panel is open", false),
            (
                "⏺ Background update waiting while this panel is open",
                false,
            ),
            ("…", false),
            ("3", false),
            ("", false),
        ] {
            let rows = screen(&[
                above,
                PANEL,
                "  Help  General   Commands",
                "",
                "  ←/→ to switch · esc to close",
            ]);
            let expected = if waits {
                opened("Help")
            } else {
                titled("Help")
            };
            assert_eq!(claude_panel(&rows, 100), expected, "{above:?}");
        }
    }

    #[test]
    fn a_screen_without_a_title_has_no_name() {
        let idle: Vec<_> = samples::CLAUDE_IDLE.lines().skip(1).collect();
        let settings = [
            WAITS,
            PANEL,
            "  Settings  Status   Config",
            "",
            "  ←/→ to switch · esc to close",
        ];
        for rows in [
            // A conversation quotes a panel. The editor has the keyboard.
            &[&settings[..], &idle].concat()[..],
            // The transcript, and an editor for something else than a message.
            &[DIALOG, "  Showing detailed transcript · ctrl+o to toggle"],
            &[DIALOG, "! ", DIALOG, "  ! for shell mode"],
            &[
                DIALOG,
                "  ⏵⏵ auto mode on · ↓ to manage",
                "",
                "  ◯ main",
                "  ◯ reviewer",
            ],
            // The cursor is in the list of agents, under the person's own status line.
            &[
                "───────────────── Look for empty input ─",
                "❯ Look for",
                "",
                DIALOG,
                "  sample on main",
                "",
                "  ◯ main",
                "❯ ◯ reviewer",
            ],
            // A request that has a reader of its own.
            &[DIALOG, " Bash command", "", "   make", "", " Esc to cancel"],
            // Parts of a dialog.
            &["  Settings Error", "", "  ❯ 1. Exit"],
            &["────", "  Settings Error", "", "  ❯ 1. Exit"],
            &[
                &format!("  {DIALOG}"),
                "  Settings Error",
                "",
                "  ❯ 1. Exit",
            ],
            &[DIALOG, "", "  Settings Error", "", "  ❯ 1. Exit"],
            &[DIALOG, "    Settings Error", "", "  ❯ 1. Exit"],
            &[DIALOG, "  Settings Error", "  ❯ 1. Exit"],
            &[DIALOG],
            &[],
        ] {
            assert_eq!(claude_panel(&screen(rows), 40), None, "{rows:#?}");
        }
    }
}
