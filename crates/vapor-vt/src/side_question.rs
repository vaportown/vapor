// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code's panel for a side question (`/btw`).
//!
//! The panel stands in place of the editor until the person closes it. A turn goes on behind it.
//! A request for permission, a message, and work that ends in the background all wait for the
//! person, and about the last Claude Code reports only that a dialog is open.
//!
//! ```text
//! ▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
//!   /btw Which empty input failed?
//!
//!     Only the one without a newline.
//!
//!   c to copy · f to fork · esc to close
//! ```
//!
//! The classic renderer draws no rule. The panel stands a blank row under what the person typed.

use crate::rows::{
    above_title_rule, at_left_edge, eq_norm_str, is_blank, is_frame_rule, is_hint_separator,
    is_panel_rule,
};

/// Whether `lines`, the whole of a terminal, end in Claude Code's panel for a side question.
///
/// The last rule that starts at the left edge is the panel's. The question stands right under it,
/// after the ones before it, and the last key closes the panel. From the seventh question on, a
/// count of those that have no room comes first. Everything that an answer draws is indented, and
/// a conversation that quotes a panel has the editor or another dialog under it.
#[must_use]
pub fn claude_side_question_open(lines: &[String]) -> bool {
    let lines = above_title_rule(lines);
    let Some(last) = lines.iter().rposition(|row| !is_blank(row)) else {
        return false;
    };
    if !esc_closes(lines) {
        return false;
    }
    let above = &lines[..last];
    let rule = above.iter().rposition(|row| {
        is_panel_rule(row)
            || ['─', '╌']
                .iter()
                .any(|glyph| is_frame_rule(row.trim_end(), *glyph))
    });
    if rule.is_some_and(|rule| is_panel_rule(&lines[rule]) && begins_aside(&lines[rule + 1..])) {
        return true;
    }
    // Any other panel has a rule there, and the command can be in its list of all commands.
    let edge = above.iter().rposition(|row| at_left_edge(row));
    edge.filter(|edge| Some(*edge) != rule).is_some_and(|edge| {
        (edge + 1..last).any(|row| is_blank(&lines[row]) && begins_aside(&lines[row + 1..]))
    })
}

/// Whether the last key that `lines` name closes what they show. Claude Code says so only about
/// what the person opened.
pub(crate) fn esc_closes(lines: &[String]) -> bool {
    let mut words = lines
        .iter()
        .rev()
        .skip_while(|row| is_blank(row))
        .take_while(|row| !is_blank(row))
        .flat_map(|row| row.split_whitespace().rev());
    ["close", "to", "esc"]
        .iter()
        .all(|key| words.next().is_some_and(|word| eq_norm_str(word, key)))
        && (words.next()).is_none_or(|word| word.chars().all(is_hint_separator))
}

/// Whether `below` begin with a side question. `(+12 earlier /btw)` can be over it.
fn begins_aside(below: &[String]) -> bool {
    let counts = |row: &String| row.trim_end().ends_with(" earlier /btw)");
    let first = usize::from(below.first().is_some_and(counts));
    (below.get(first))
        .and_then(|row| row.strip_prefix("  /btw"))
        .is_some_and(|question| question.is_empty() || question.starts_with(' '))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProviderKind, menu_waits, samples};

    fn rows(frame: &[&str]) -> Vec<String> {
        frame.iter().map(|row| (*row).to_owned()).collect()
    }

    const TALK: [&str; 4] = ["❯ Check the parser.", "", "⏺ It accepts an empty list.", ""];
    const RULE: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";
    const WAITS: &str = "Background update waiting while this panel is open";

    /// The panels as Claude Code 2.1.358 draws them, with other words.
    fn panels() -> Vec<Vec<&'static str>> {
        vec![
            vec![
                "  /btw Which input failed?",
                "",
                "    ✻ Answering…",
                "",
                "  esc to close",
            ],
            vec![
                "  /btw Which input failed?",
                "",
                "    Two of them:",
                "    1. The empty one.",
                "    2. The one without a newline.",
                "",
                "  c to copy · f to fork · esc to close",
            ],
            // A narrow terminal wraps the keys.
            vec![
                "  /btw Which input…",
                "",
                "    1. The empty one.",
                "    2. The other.   ↓",
                "",
                "  ↑/↓ to scroll · c to copy",
                "  · f to fork · esc to close",
            ],
            vec![
                "  /btw Which input…",
                "  /btw And which new…",
                "",
                "    The second.",
                "",
                "  tab to browse · c to copy",
                "  · f to fork · x to clear",
                "  history · esc to",
                "  close",
            ],
            // Five earlier questions have room. A count stands for the others.
            vec![
                "  (+12 earlier /btw)",
                "  /btw Which input failed first?",
                "  /btw Which input failed next?",
                "",
                "    The empty one.",
                "",
                "  tab to browse · c to copy · f to fork · x to clear history · esc to close",
            ],
            // The answer has a rule of its own.
            vec![
                "  /btw Which input failed?",
                "",
                "    The empty one.",
                "    ──────────────────",
                "    The other passed.",
                "",
                "  c to copy · esc to close",
            ],
            vec![
                "  /btw Which input failed?",
                "",
                "    The empty one.",
                "",
                "  A request is waiting for your answer. It shows once this panel closes.",
                "",
                "  c to copy · f to fork · esc to close",
            ],
            vec![
                "  /btw Which input failed?",
                "",
                "    ✢ Rate limited · retrying in 4s · attempt 4/10",
                "",
                "  esc to close",
            ],
        ]
    }

    #[test]
    fn an_open_side_question_is_known_and_is_no_menu() {
        // The classic renderer draws no rule over the panel. It leaves the command above it, and a
        // long one goes on in more rows.
        let tops = [
            &[RULE][..],
            &["▔▔▔▔▔▔▔▔▔▔ ctrl+y to paste deleted text ▔"],
            &["▔ ctrl+y to paste deleted text ▔"],
            &[WAITS, RULE],
            &["❯ /btw Which input failed?", ""],
            &[
                "❯ /btw Which of the many",
                "  input files failed?",
                WAITS,
                "",
            ],
            &["❯ /btw Which?", "─────────────── Dinner plans ─", ""],
            &["❯ /btw Which?", "─────────────── Dinner plans ─", WAITS, ""],
        ];
        for (panel, top) in panels()
            .iter()
            .flat_map(|panel| tops.map(|top| (panel, top)))
        {
            let mut screen = rows(&TALK);
            screen.extend(rows(top));
            screen.extend(rows(panel));
            for blank in [0, 3] {
                screen.extend(std::iter::repeat_n(String::new(), blank));
                assert!(claude_side_question_open(&screen), "{screen:#?}");
                // The conversation's own prompt and a numbered answer are no choices.
                assert!(
                    !menu_waits(ProviderKind::ClaudeCode, &screen, 30),
                    "{screen:#?}"
                );
            }
        }
    }

    #[test]
    fn anything_else_is_no_side_question() {
        let panel = &panels()[1];
        let open = [&[RULE][..], panel].concat();
        let under = |more: &[&str]| rows(&[&open[..], more].concat());
        let idle: Vec<_> = samples::CLAUDE_IDLE.lines().skip(1).collect();
        for screen in [
            // A conversation quotes a panel. The editor or another dialog has the keyboard.
            under(&idle),
            under(&["", RULE, "  Settings", "", "  esc to close"]),
            under(&[
                "",
                "──────────────────────────────",
                " Bash command",
                "",
                " Esc to close",
            ]),
            under(&["", "  Esc to cancel · Tab to amend"]),
            under(&["", "  Showing detailed transcript · ctrl+o to toggle"]),
            // The same quote without the rule, as the classic renderer draws the panel.
            rows(&[&["⏺ It looks like this:", ""], &panel[..], &idle].concat()),
            rows(&[&["❯ /btw What failed?"], &panel[..]].concat()),
            // The command in a list of all commands.
            rows(&[RULE, "  Help", "", "  /btw Ask aside", "", "  esc to close"]),
            rows(&[
                "──────────────────────────────",
                "  Help",
                "",
                "  /btw Ask aside",
                "",
                "  esc to close",
            ]),
            rows(&[
                "⏺ These have no rule:",
                "  /agents",
                "  /btw Ask aside",
                "",
                "  esc to close",
            ]),
            // Parts of a panel.
            rows(&open[..open.len() - 1]),
            rows(&open[1..]),
            rows(&[RULE, "  /btwx", "", "  esc to close"]),
            rows(&[RULE, "/btw What failed?", "", "  esc to close"]),
            rows(&[RULE, "  Usage: 40 percent of /btw", "", "  esc to close"]),
            rows(&[RULE, "  /btw What failed?", "", "  Press esc to close"]),
            rows(&["▔▔▔▔", "  /btw What failed?", "", "  esc to close"]),
            // A reply quotes one, so its rule isn't at the left edge.
            rows(&[
                "  ▔▔▔▔▔▔▔▔▔▔▔▔",
                "  /btw What failed?",
                "",
                "  esc to close",
            ]),
            rows(&[RULE, "  (+1 earlier /btw)", "", "  esc to close"]),
            rows(&[RULE, "  (+1 earlier /btw)", "  esc to close"]),
            rows(&[
                RULE,
                "  (+1 more)",
                "  /btw What failed?",
                "",
                "  esc to close",
            ]),
            rows(&[RULE]),
            rows(&["  esc to close"]),
            rows(&[]),
        ] {
            assert!(!claude_side_question_open(&screen), "{screen:#?}");
        }
    }
}
