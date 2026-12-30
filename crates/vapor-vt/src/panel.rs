// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The title of the panel or dialog that has the keyboard instead of Claude Code's editor.
//!
//! About many of them Claude Code reports only that a dialog is open. It draws them all with a
//! rule from the left edge and the title right under it. About a panel that the person opened, it
//! also says when work waits:
//!
//! ```text
//! Background update waiting while this panel is open
//! ▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
//!   Settings  Status   Config   Usage   Stats
//!
//!   Version: 2.1.358
//!
//!   ←/→ to switch · esc to close
//! ```
//!
//! The classic renderer draws every rule with `─`. It puts that line a row higher or, for some
//! panels, under everything else.

use crate::claude_screen::{composer_bounds, wraps_onto};
use crate::rows::{
    above_title_rule, at_left_edge, indent, is_blank, is_frame_rule, is_panel_rule, starts_with_ci,
    text_width,
};
use crate::side_question::{claude_side_question_open, esc_closes};

/// The most rows that a narrow terminal wraps a title into.
const TITLE_ROWS: usize = 4;

/// What has the keyboard instead of Claude Code's editor, by its title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudePanel {
    /// The person opened it. Esc closes it and answers nothing.
    Opened(String),
    /// Any other panel or dialog. Esc can be an answer here.
    Titled(String),
}

/// What `lines`, the whole of a terminal `cols` wide, show in place of Claude Code's editor.
///
/// The last row at the left edge is the dialog's rule. Its title is indented by two spaces, and
/// tabs can follow. The requests that Claude Code names itself have another indent. A title that
/// is a command keeps only the command, so the words of a side question stay out.
#[must_use]
pub fn claude_panel(lines: &[String], cols: usize) -> Option<ClaudePanel> {
    let last = lines.iter().rposition(|row| !is_blank(row))?;
    let under = says_work_waits(&lines[last]);
    let lines = above_title_rule(if under { &lines[..last] } else { lines });
    if claude_side_question_open(lines) {
        return Some(ClaudePanel::Opened("/btw".to_owned()));
    }
    // An example can have rules of its own.
    let rule = lines
        .iter()
        .rposition(|row| at_left_edge(row) && !is_frame_rule(row.trim_end(), '╌'))?;
    let (above, below) = (&lines[..rule], &lines[rule + 1..]);
    let over = if is_panel_rule(&lines[rule]) {
        above.last()
    } else if is_frame_rule(lines[rule].trim_end(), '─') {
        // The editor has such a rule under its draft, and the person's status line can follow.
        // What the conversation quotes has the editor under it. The transcript has a rule above
        // its footer, the last row. The rows above the screen can keep the top of an old editor,
        // but only a draft, whose rows are indented, stands between the two rules of one.
        let editor = composer_bounds(lines).is_some_and(|(top, bottom, _)| {
            bottom == rule
                && is_draft(&lines[top + 1])
                && !lines[top + 2..bottom].iter().any(|row| at_left_edge(row))
        });
        let mut after = below.iter().skip_while(|row| !is_blank(row));
        if editor || after.all(|row| is_blank(row)) {
            return None;
        }
        above
            .split_last()
            .and_then(|(gap, above)| above.last().filter(|_| is_blank(gap)))
    } else {
        return None;
    };
    let title = title(below, cols)?;
    let opened = under || over.is_some_and(|row| says_work_waits(row)) || esc_closes(lines);
    Some(if opened {
        ClaudePanel::Opened(title)
    } else {
        ClaudePanel::Titled(title)
    })
}

/// [`claude_panel`] while Claude Code reports an open dialog. `rows` are those that scrolled off
/// and the whole of the terminal under them.
///
/// The top of a dialog that is taller than the terminal scrolls off. And the classic renderer
/// leaves a panel from a turn above the editor, which is there without the keyboard.
#[must_use]
pub fn claude_reported_panel(rows: &[String], cols: usize) -> Option<ClaudePanel> {
    claude_panel(rows, cols).or_else(|| {
        let (top, ..) = composer_bounds(rows).filter(|(top, ..)| is_draft(&rows[top + 1]))?;
        // Without its keys at the end, this is conversation.
        panel_keys(&rows[..top])
            .then(|| claude_panel(&rows[..top], cols))
            .flatten()
    })
}

impl crate::VtScreen {
    /// Between erasing the classic panel and drawing its editor, the turn can stand alone.
    #[must_use]
    pub fn claude_panel_erased(&self) -> bool {
        self.visible_lines()
            .iter()
            .rev()
            .find(|r| !is_blank(r))
            .is_some_and(|r| finished_turn(r))
    }

    /// The visible rows above the classic editor that end with the panel's controls.
    #[must_use]
    pub fn claude_panel_rows(lines: &[String]) -> Option<&[String]> {
        let (top, ..) = composer_bounds(lines)?;
        let above = &lines[..top];
        (is_draft(&lines[top + 1]) && panel_keys(above)).then_some(above)
    }

    /// A panel opened during a turn in Claude Code's classic renderer can keep the keyboard
    /// even after the client reports that it finished. Its keys sit above the editor and its
    /// title follows the turn's progress or duration. A quote ends before the duration.
    #[must_use]
    pub fn claude_panel_over_editor(&self, lines: &[String]) -> Option<ClaudePanel> {
        if self.alternate() || !self.frame_complete() || !self.drawn_since_resize() {
            return None;
        }
        Self::claude_panel_rows(lines)?;
        // A tall panel can have both the turn and the title above the visible rows.
        let text = self.tail_text(self.scrollback_len() + self.rows());
        let rows: Vec<_> = text.lines().map(str::to_owned).collect();
        let (top, ..) = composer_bounds(&rows)?;
        let above = &rows[..top];
        let turn = above.iter().rev().find(|row| {
            at_left_edge(row) && !is_frame_rule(row.trim_end(), '─') && !says_work_waits(row)
        })?;
        if finished_turn(turn) || crate::claude_progress_row(turn) {
            claude_panel(above, self.cols())
        } else {
            None
        }
    }
}

fn finished_turn(row: &str) -> bool {
    row.starts_with("✻ ") && row.contains(" for ")
}

fn panel_keys(above: &[String]) -> bool {
    above
        .iter()
        .rev()
        .skip_while(|row| is_blank(row))
        .take_while(|row| !is_blank(row))
        .flat_map(|row| row.split_whitespace())
        .any(|word| word == "esc")
}

/// Whether `row`, the first under the editor's rule, has its mark.
fn is_draft(row: &str) -> bool {
    row.trim_start().starts_with(['❯', '>', '!', '#'])
}

/// The title that `below`, the rows under the rule, begin with.
fn title(below: &[String], cols: usize) -> Option<String> {
    let first = title_row(below.first()?)?;
    if first.starts_with('/') {
        return first.split_whitespace().next().map(str::to_owned);
    }
    if let Some((title, _tabs)) = first.split_once("  ") {
        return Some(title.to_owned());
    }
    let mut title = first.to_owned();
    for rows in below.windows(2).take(TITLE_ROWS - 1) {
        let more = rows[1].strip_prefix("  ").unwrap_or_default().trim_end();
        if !splits_a_word(&rows[0], more, cols) {
            // Some titles have their description in the next row.
            if title_row(&rows[1]).is_none() || !wraps_onto(&rows[0], more, cols) {
                break;
            }
            title.push(' ');
        }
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

/// Whether a word that is longer than a row goes on from `row` in `next`, a trimmed one. The row
/// can be a column short, because the space after a full one counts and isn't drawn.
fn splits_a_word(row: &str, next: &str, cols: usize) -> bool {
    let room = cols.saturating_sub(2 * indent(row));
    let row = row.trim();
    let start = text_width(row.rsplit(' ').next().unwrap_or_default());
    let end = text_width(next.split(' ').next().unwrap_or_default());
    end > 0 && text_width(row) + 1 >= room && start + end > room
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
    /// The rule for some seconds after the person deleted a draft, also in a narrow terminal.
    const OFFERS: [&str; 2] = [
        "▔▔▔▔▔▔▔▔ ctrl+y to paste deleted text ▔",
        "▔ ctrl+y to paste deleted text ▔",
    ];
    const DIALOG: &str = "────────────────────────────────────────";
    /// The top of the editor in a session with a title.
    const NAME: &str = "───────────────────────── Dinner plans ─";
    const MODEL: [&str; 9] = [
        "  Select model",
        "  Your pick is the default for new",
        "  sessions. For other models, use",
        "  --model.",
        "",
        "  ❯ 1. Default        ✔  Use the",
        "    2. Sample            Another one",
        "",
        "  enter to save · esc to cancel",
    ];
    const SETTINGS: [&str; 7] = [
        "  Settings  Status   Config   Usage",
        "            Stats",
        "",
        "  ❯ Auto-compact",
        "      on",
        "",
        "  ↑ to switch tabs · esc to go back",
    ];
    const QUESTION: [&str; 6] = [
        "  /btw Which input failed?",
        "",
        "    1. The empty one.",
        "    2. The one without a newline.",
        "",
        "  c to copy · f to fork · esc to close",
    ];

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
                &SETTINGS,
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
                    "",
                    "  ←/→ to switch · ↓ to go to list ·",
                    "  esc to close",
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
            (40, WAITS, &MODEL, "Select model"),
            (
                40,
                WAITS,
                &[
                    "  Wait for the sample check",
                    "  shell",
                    "",
                    "  Status:   running",
                    "",
                    "  ← to go back · esc to close",
                ],
                "Wait for the sample check",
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
            // Without that line only the last key tells whether Esc answers something.
            rows[1] = "";
            let closes = below
                .last()
                .is_some_and(|keys| keys.ends_with("esc to close"));
            let expected = if closes { opened(title) } else { titled(title) };
            assert_eq!(claude_panel(&screen(&rows), cols), expected, "{rows:#?}");
            for offers in OFFERS {
                rows[2] = offers;
                assert_eq!(claude_panel(&screen(&rows), cols), expected, "{rows:#?}");
            }
        }
    }

    /// Every rule has the same sign there, and the line about the work is somewhere else.
    #[test]
    fn a_panel_of_the_classic_renderer_has_its_title() {
        for (name, waits) in [
            (&[][..], &[][..]),
            (&[], &[WAITS]),
            (&[NAME], &[]),
            (&[NAME], &[WAITS]),
            (&[NAME], &["2 background updates waiting while this…"]),
        ] {
            let told = |title| {
                if waits.is_empty() {
                    titled(title)
                } else {
                    opened(title)
                }
            };
            for (rows, expected) in [
                (
                    [&["❯ /config", "", DIALOG], &SETTINGS[..], name, waits].concat(),
                    told("Settings"),
                ),
                (
                    [&["❯ /model"], name, waits, &["", DIALOG], &MODEL].concat(),
                    told("Select model"),
                ),
                (
                    [
                        &["❯ /btw Which input failed?"],
                        name,
                        waits,
                        &[""],
                        &QUESTION,
                    ]
                    .concat(),
                    opened("/btw"),
                ),
            ] {
                let screen = screen(&rows);
                assert_eq!(claude_panel(&screen, 40), expected, "{rows:#?}");
                assert_eq!(claude_reported_panel(&screen, 40), expected, "{rows:#?}");
            }
        }
    }

    /// The classic renderer keeps a panel from a turn above the editor. The screen can't tell it
    /// from a quote, but the client says that a dialog is open.
    #[test]
    fn a_reported_panel_can_have_the_editor_under_it() {
        for top in [DIALOG, NAME] {
            let editor = ["", top, "❯ ", DIALOG, "  ⏵⏵ auto mode on", ""];
            for waits in [&[][..], &[WAITS]] {
                let over = [&["✻ Worked for 5s"], waits, &[""]].concat();
                let told = |title| {
                    if waits.is_empty() {
                        titled(title)
                    } else {
                        opened(title)
                    }
                };
                for (panel, expected) in [
                    (&QUESTION[..], opened("/btw")),
                    (&[&[DIALOG], &MODEL[..]].concat(), told("Select model")),
                    (&[&[DIALOG], &SETTINGS[..]].concat(), told("Settings")),
                    (
                        &[DIALOG, "  Settings  Status", "", "  esc to close"],
                        opened("Settings"),
                    ),
                    (
                        &[WAITS, PANEL, "  Theme", "", "  esc to cancel"],
                        opened("Theme"),
                    ),
                    // These rows are conversation.
                    (&["⏺ Then press esc to close it."], None),
                    (&["  Select model", "", "  esc to close"], None),
                    (&[DIALOG, "  Select model", "", "  ❯ 1. Default"], None),
                    (
                        &[&[DIALOG], &MODEL[..], &["", "⏺ Press esc to cancel."]].concat(),
                        None,
                    ),
                    (&[], None),
                ] {
                    let rows = screen(&[&over, panel, &editor].concat());
                    assert_eq!(claude_panel(&rows, 40), None, "{rows:#?}");
                    assert_eq!(claude_reported_panel(&rows, 40), expected, "{rows:#?}");
                }
            }
        }
        let idle: Vec<_> = samples::CLAUDE_IDLE.lines().map(str::to_owned).collect();
        assert_eq!(claude_reported_panel(&idle, 40), None);
    }

    // [queue.unsure] The keyboard belongs to the panel after the turn ends. The
    // conversation can quote the whole panel before the turn's last row.
    #[test]
    fn a_classic_panel_follows_the_turn_even_when_its_title_scrolled_off() {
        for cols in [40, 60, 80] {
            let rule = "─".repeat(cols);
            let footer = ["", &rule, "❯ ", &rule, "  ? for shortcuts"];
            let at = |top: &[&str], panel: &[&str], mode: &str| {
                let mut screen = crate::VtScreen::new(10, cols, 50);
                let all = [&TALK[..], top, panel, &footer].concat().join("\r\n");
                let bytes = format!("{mode}{all}");
                for chunk in bytes.as_bytes().chunks(7) {
                    screen.feed(chunk);
                }
                screen.claude_panel_over_editor(&screen.visible_lines())
            };
            for turn in ["✻ Brewed for 3s · done 4:05 PM", "✳ Thinking…"] {
                for (panel, expected) in [
                    (QUESTION.to_vec(), opened("/btw")),
                    (
                        [&[rule.as_str()][..], &MODEL].concat(),
                        titled("Select model"),
                    ),
                ] {
                    assert_eq!(at(&[turn, ""], &panel, ""), expected);
                    assert_eq!(at(&[turn, ""], &panel, "\x1b[?1049h"), None);
                    assert_eq!(at(&[turn, ""], &panel, "\x1b[?2026h"), None);
                    assert_eq!(
                        at(&[turn, "", "⏺ It looks like this.", ""], &panel, ""),
                        None
                    );
                    assert_eq!(at(&[], &panel, ""), None);
                }
            }
        }
    }

    /// What is lowest has the keyboard.
    #[test]
    fn a_panel_under_an_editor_has_its_title() {
        let editor = [DIALOG, "❯ Look for", DIALOG, "  ⏵⏵ auto mode on", ""];
        for rule in [PANEL, DIALOG] {
            let rows = screen(&[&editor[..], &[rule], &MODEL].concat());
            let title = titled("Select model");
            assert_eq!(claude_panel(&rows, 40), title, "{rows:#?}");
            assert_eq!(claude_reported_panel(&rows, 40), title, "{rows:#?}");
        }
    }

    /// The rows above the screen keep the top of a tall dialog, and of those before it.
    #[test]
    fn a_dialog_whose_top_scrolled_off_has_its_title() {
        let head = [
            DIALOG,
            "  Auto mode can't check actions in",
            "  this session",
        ];
        let mut rows = vec!["", DIALOG, "  Select model", ""];
        rows.extend(head);
        rows.extend(head);
        rows.extend(["", "  Its safety check can't run here."].repeat(20));
        rows.extend([
            " ↑ 13 more lines",
            "  enter to stay in auto mode ·",
            "  esc to cancel",
        ]);
        let title = titled("Auto mode can't check actions in this session");
        assert_eq!(claude_reported_panel(&screen(&rows), 40), title);
        assert_eq!(claude_panel(&screen(&rows[30..]), 40), None);
        // The conversation went on after that dialog, so its title belongs to nothing here.
        rows.extend([
            "",
            "⏺ The turn stopped.",
            "",
            "  ❯ 1. Go on",
            "",
            "  esc to cancel",
        ]);
        assert_eq!(claude_reported_panel(&screen(&rows), 40), None);
    }

    // [queue.unsure] The classic renderer leaves an old draft in the rows above the screen. The
    // rows of a draft are indented, so it ended where something begins at the left edge.
    #[test]
    fn an_old_draft_over_a_tall_dialog_is_not_its_editor() {
        for top in [DIALOG, NAME] {
            for between in [
                &["", "⏺ The turn went on.", ""][..],
                &["  and its second row", "· Thinking…", ""],
                &["", "❯ /config", ""],
            ] {
                let rows = [&[top, "❯ A draft"], between, &[DIALOG], &SETTINGS].concat();
                let shown = claude_reported_panel(&screen(&rows), 40);
                assert_eq!(shown, titled("Settings"), "{rows:#?}");
            }
            let draft = [
                top,
                "❯ A draft",
                "  and its second row",
                DIALOG,
                "  Settings",
            ];
            assert_eq!(claude_reported_panel(&screen(&draft), 40), None);
        }
    }

    /// The question of the person stays in the terminal.
    #[test]
    fn a_side_question_is_known_by_its_command_alone() {
        for (question, keys) in [
            ("  /btw Which input failed?", "  c to copy · esc to close"),
            ("  /btw Which one?  The other", "  esc to close"),
            ("  (+12 earlier /btw)\n  /btw Which next?", "  esc to close"),
        ] {
            for above in [&["", PANEL][..], &[WAITS, PANEL], &["❯ /btw", WAITS, ""]] {
                let mut rows = above.to_vec();
                rows.extend(question.lines());
                rows.extend(["", "    The empty one.", "", keys]);
                assert_eq!(
                    claude_panel(&screen(&rows), 100),
                    opened("/btw"),
                    "{rows:#?}"
                );
                // The keys can be off the screen.
                rows.truncate(rows.len() - 2);
                for cut in [
                    claude_panel(&screen(&rows), 100),
                    claude_reported_panel(&screen(&rows), 100),
                ] {
                    let words = format!("{cut:?}");
                    assert!(!words.contains("Which"), "{words}");
                }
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

    /// A project chooses the name of a server. A word that has no room in one row goes on in the
    /// next, whatever it begins with there. After a full row it can break a column early.
    #[test]
    fn a_title_goes_on_in_the_next_rows() {
        let long = "New MCP server found in this project: sample-server-with-a-name-that-is-longer-than-one-row-of-this-text";
        let found = "  New MCP server found in this";
        for (cols, head, title) in [
            (
                80,
                &[
                    "  New MCP server found in this project:",
                    "  sample-server-with-a-name-that-is-longer-than-one-row-of-this-text",
                ][..],
                long,
            ),
            (
                40,
                &[
                    found,
                    "  project:",
                    "  sample-server-with-a-name-that-is-lo",
                    "  nger-than-one-row-of-this-text",
                ],
                long,
            ),
            (
                32,
                &[
                    found,
                    "  project: sample-server-with",
                    "  -a-name-that-is-longer-than-",
                    "  one-row-of-this-text",
                ],
                long,
            ),
            // The rest of a longer one says little.
            (
                32,
                &[
                    found,
                    "  project: sample-server-with",
                    "  -a-name-that-is-longer-than-",
                    "  one-row-of-this-text-and-lon",
                    "  ger-than-four",
                ],
                "New MCP server found in this project: sample-server-with-a-name-that-is-longer-than-one-row-of-this-text-and-lon",
            ),
            // A row with room for the next word ended the title.
            (
                32,
                &["  Remove sample-one", "  server"],
                "Remove sample-one",
            ),
            (32, &[found, "  - sample"], "New MCP server found in this"),
        ] {
            let rows = [&[DIALOG], head, &["", "  enter to confirm · esc to reject"]].concat();
            assert_eq!(
                claude_panel(&screen(&rows), cols),
                titled(title),
                "{rows:#?}"
            );
        }
    }

    #[test]
    fn work_waits_only_where_claude_code_says_so() {
        let help = ["  Help  General   Commands", "", "  esc to cancel"];
        let told = |waits| {
            if waits {
                opened("Help")
            } else {
                titled("Help")
            }
        };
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
            let rows = screen(&[&[above, PANEL], &help[..]].concat());
            assert_eq!(claude_panel(&rows, 100), told(waits), "{above:?}");
        }
        // Each renderer has its own place for the line.
        for (rule, gap, waits) in [
            (PANEL, &[][..], true),
            (PANEL, &[""], false),
            (DIALOG, &[], false),
            (DIALOG, &[""], true),
            (DIALOG, &["", ""], false),
            (DIALOG, &["  ⎿  Ran 2 tests"], false),
        ] {
            let rows = screen(&[&[WAITS][..], gap, &[rule], &help].concat());
            assert_eq!(claude_panel(&rows, 100), told(waits), "{rows:#?}");
        }
        // Claude Code says about what the person opened that Esc closes it.
        for (keys, closes) in [
            ("  ←/→ to switch · esc to close", true),
            ("  esc to close", true),
            ("  Press esc to close", false),
            ("  esc to close · enter to save", false),
            ("  esc to go back", false),
        ] {
            for rule in [PANEL, DIALOG] {
                let rows = screen(&[rule, help[0], "", keys]);
                assert_eq!(claude_panel(&rows, 100), told(closes), "{keys:?}");
            }
        }
    }

    #[test]
    fn a_screen_without_a_title_has_no_name() {
        for rows in [
            // The conversation went on, and this menu has no title.
            &[
                &[DIALOG],
                &MODEL[..],
                &["⏺ Done.", "", "  ❯ 1. Yes", "", "  esc to cancel"],
            ]
            .concat()[..],
            &[
                &[PANEL],
                &MODEL[..],
                &["⏺ Done.", "", "  ❯ 1. Yes", "", "  esc to cancel"],
            ]
            .concat(),
            // The transcript, and an editor for something else than a message.
            &[DIALOG, "  Showing detailed transcript · ctrl+o to toggle"],
            &[
                DIALOG,
                "  Effort",
                "",
                "  esc to close",
                "",
                DIALOG,
                "⏺ That was the panel.",
                DIALOG,
                "  Showing detailed transcript · ctrl+o to toggle",
            ],
            &[DIALOG, "! ", DIALOG, "  ! for shell mode"],
            &[
                DIALOG,
                "  ⏵⏵ auto mode on · ↓ to manage",
                "",
                "  ◯ main",
                "  ◯ reviewer",
            ],
            // The person's own status line and the agents are under the editor. The cursor can be
            // in either.
            &[
                DIALOG,
                "❯ Look for",
                DIALOG,
                "  sample on main",
                "",
                "  ◯ main",
                "  ◯ reviewer",
            ],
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
            assert_eq!(claude_reported_panel(&screen(rows), 40), None, "{rows:#?}");
        }
    }
}
