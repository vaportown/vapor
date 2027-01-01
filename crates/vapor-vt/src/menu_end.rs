// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Whether a menu or a form holds the keyboard. This finds the dialogs that no other reader
//! knows, and those whose top is off the screen.
//!
//! Only the end of the screen counts: the client's keys for an answer as its last row, and a
//! choice above them. A menu that the conversation quotes has the client's editor under it.

use std::borrow::Cow;

use crate::approval::{may_wrap_into, numbered};
use crate::rows::{
    above_title_rule, enter_answers, hint_clauses, is_blank, is_decorative, menu_option,
    starts_with_ci, strip_box_frame,
};
use crate::side_question::claude_side_question_open;
use crate::{ProviderKind, antigravity_screen, claude_screen, codex_screen};

/// The most rows that a narrow terminal wraps the key row into, and the most rows under the
/// choices of a menu whose key row isn't known.
const KEY_ROWS: usize = 4;
/// The most rows between the key row and a choice: the description of that choice, or what
/// the client says about the menu.
const CHOICE_REACH: usize = 16;
/// The most rows that a narrow terminal wraps Antigravity's footer into.
const FOOTER_ROWS: usize = 3;

/// Whether `lines`, the whole of a terminal `cols` wide, end in a menu or a form that waits
/// for the person.
#[must_use]
pub fn menu_waits(provider: ProviderKind, lines: &[String], cols: usize) -> bool {
    match provider {
        ProviderKind::ClaudeCode => {
            let lines = above_title_rule(lines);
            // An answer to a side question can have numbered lines. Its keys choose none of them.
            !claude_side_question_open(lines)
                && claude_screen::composer(lines).is_none()
                && (ends_in_keys(lines, cols, '❯') || ends_in_choices(lines, '❯', true))
        }
        // In Codex a draft of numbered lines looks like choices.
        ProviderKind::Codex => match codex_screen::split_side_panes(lines) {
            Some((left, right, divider)) => {
                ends_in_keys(&left, divider, '›')
                    || ends_in_keys(&right, cols.saturating_sub(divider + 1), '›')
            }
            None => ends_in_keys(lines, cols, '›'),
        },
        ProviderKind::Grok => crate::grok_screen::permission(lines).is_some(),
        ProviderKind::Antigravity => {
            // Its footer stands under a menu as it does under the editor. Only the last row can
            // hold a model alone: above it, that is a choice.
            let is_footer = |up: usize, row: &str| {
                antigravity_screen::mode_footer(row)
                    || (up == 0 && antigravity_screen::model_footer(row))
                    || ["esc to cancel", "? for shortcuts"]
                        .iter()
                        .any(|keys| starts_with_ci(row.trim_start(), keys))
            };
            let footer = (0..lines.len())
                .rev()
                .filter(|at| !is_blank(&lines[*at]))
                .take_while(|at| !is_decorative(&lines[*at]))
                .take(FOOTER_ROWS)
                .enumerate()
                .filter(|(up, at)| is_footer(*up, &lines[*at]))
                .last()
                .map(|(_, at)| at);
            let menu = &lines[..footer.unwrap_or(lines.len())];
            !antigravity_screen::ends_in_editor(menu)
                && (ends_in_keys(menu, cols, '>') || ends_in_choices(menu, '>', false))
        }
    }
}

/// Whether the last rows are the client's keys for an answer. An Enter key is enough, because
/// a form can be without choices. The other keys can also close what only informs the person,
/// so they need a choice above them.
fn ends_in_keys(lines: &[String], cols: usize, pointer: char) -> bool {
    let Some(last) = lines
        .iter()
        .rposition(|row| !is_blank(row) && !is_decorative(row))
    else {
        return false;
    };
    let mut keys = Cow::Borrowed(strip_box_frame(&lines[last]));
    let mut first = last;
    loop {
        match answer_keys(&keys) {
            Some(Key::Enter) => return true,
            Some(Key::Other)
                if lines[first.saturating_sub(CHOICE_REACH)..first]
                    .iter()
                    .any(|row| is_choice(row, pointer)) =>
            {
                return true;
            }
            _ => {}
        }
        if first == 0 || last - first + 1 == KEY_ROWS {
            return false;
        }
        let above = &lines[first - 1];
        if is_blank(above) || is_decorative(above) || !may_wrap_into(above, &lines[first], cols) {
            return false;
        }
        first -= 1;
        keys = Cow::Owned(format!("{} {keys}", strip_box_frame(above)));
    }
}

/// Whether the last rows are numbered choices with one pointer, and at most a few rows that
/// the client says about them. Claude Code draws some menus without a key row. In a client
/// whose menus are `indented`, a pointer at the left edge marks what the person sent.
fn ends_in_choices(lines: &[String], pointer: char, indented: bool) -> bool {
    let (rows, bare): (Vec<&String>, Vec<&str>) = lines
        .iter()
        .map(|row| (row, strip_box_frame(row)))
        .filter(|(_, bare)| !bare.is_empty() && !is_decorative(bare))
        .unzip();
    numbered(&bare, bare.len(), pointer).is_some_and(|choices| {
        let mut pointed = choices.iter().filter(|choice| choice.pointed);
        let one = pointed.next().map(|choice| rows[choice.row]);
        one.is_some_and(|row| !(indented && row.starts_with(pointer)))
            && pointed.next().is_none()
            && choices[1..]
                .last()
                .is_some_and(|last| rows.len() <= last.row + 1 + KEY_ROWS)
    })
}

/// A row with a number or with the menu's pointer.
fn is_choice(row: &str, pointer: char) -> bool {
    let row = strip_box_frame(row);
    menu_option(row).is_some_and(|choice| choice.digit.is_some())
        || row
            .strip_prefix(pointer)
            .is_some_and(|label| label.starts_with(' ') && !is_blank(label))
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Enter,
    Other,
}

/// What `row` offers when it is a key row: one that has an Enter key, or that starts with
/// another key for an answer.
fn answer_keys(row: &str) -> Option<Key> {
    let mut keys = hint_clauses(row).map(answer_key);
    let first = keys.next()?;
    if keys.any(|key| key == Some(Key::Enter)) {
        return Some(Key::Enter);
    }
    first
}

/// The key that `clause` names for an answer, as in `Press enter to confirm`. Keys that
/// scroll, send a draft, or interrupt a turn answer nothing.
fn answer_key(clause: &str) -> Option<Key> {
    const ESC: [&str; 12] = [
        "cancel", "exit", "skip", "close", "dismiss", "decline", "reject", "deny", "go", "back",
        "quit", "continue",
    ];
    const ARROWS: [&str; 7] = [
        "navigate", "select", "choose", "move", "change", "switch", "pick",
    ];
    let is = |word: &str, names: &[&str]| names.iter().any(|name| word.eq_ignore_ascii_case(name));
    let mut words = clause.split_whitespace().peekable();
    words.next_if(|word| is(word, &["press", "keyboard:"]));
    let key = words.next()?;
    words.next_if(|word| is(word, &["to"]));
    let verb = words
        .next()?
        .trim_end_matches(|c: char| !c.is_alphanumeric());
    if enter_answers(key, verb) {
        return Some(Key::Enter);
    }
    let answers = (is(key, &["esc", "escape"]) && is(verb, &ESC))
        || (key.chars().all(|c| "↑↓←→/".contains(c)) && is(verb, &ARROWS))
        || (is(key, &["tab"]) && is(verb, &["amend", "add"]))
        || (is(key, &["space"]) && is(verb, &["toggle", "select"]));
    answers.then_some(Key::Other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;
    use ProviderKind::{Antigravity, ClaudeCode, Codex};

    fn rows(frame: &str) -> Vec<String> {
        frame
            .trim_start_matches("\x1b[2J\x1b[H")
            .lines()
            .map(|row| row.trim_end().to_owned())
            .collect()
    }

    /// `frame` as a client draws it in a terminal `cols` wide: it breaks a row before the
    /// first word that doesn't fit, and the right side of a footer moves with the edge.
    fn narrowed(frame: &str, cols: usize) -> Vec<String> {
        let mut drawn = Vec::new();
        for row in rows(frame) {
            if let Some((left, right)) = row.rsplit_once("        ") {
                let left = left.trim_end();
                let gap = cols.saturating_sub(left.chars().count() + 1);
                let row = format!("{left} {right:>gap$}");
                drawn.push(row.chars().take(cols).collect());
                continue;
            }
            if is_decorative(&row) || row.chars().count() <= cols {
                drawn.push(row.chars().take(cols).collect());
                continue;
            }
            let mut line = row[..row.len() - row.trim_start().len()].to_owned();
            for word in row.split_whitespace() {
                if !line.trim().is_empty() {
                    if line.chars().count() + 1 + word.chars().count() > cols {
                        drawn.push(std::mem::take(&mut line));
                    } else {
                        line.push(' ');
                    }
                }
                line.push_str(word);
            }
            drawn.push(line);
        }
        drawn
    }

    /// A long plan. Claude Code asks about it without a key row when it knows no editor.
    const CLAUDE_PLAN: &str = "   Step 38: sort the parts.\n   Step 39: count the parts.\n\n   Would you like to proceed?\n\n   ❯ 1. Yes, and use auto mode\n     2. Yes, manually approve edits\n     3. No, keep planning";
    const CLAUDE_PLAN_WITH_EDITOR: &str = "   Would you like to proceed?\n\n   ❯ 1. Yes, and use auto mode\n     2. Yes, manually approve edits\n     3. Tell Claude what to change\n\n   ctrl-g to edit in Vim · ~/plans/sort-the-parts.md";
    const CLAUDE_ASK: &str = "  Do you prefer tea or coffee?\n\n  ❯ 1. Tea\n       You prefer tea.\n    2. Coffee\n       You prefer coffee.\n\n  ↑/↓ to navigate · Enter to select · Esc to cancel";
    const CLAUDE_SEARCH: &str = "  Which branch?\n\n  ❯ main\n    next\n\n  Type to search · Enter to select · Esc to cancel";
    const CODEX_HOOKS: &str = "  Hooks need review\n  2 hooks are new or changed.\n\n› 1. Review hooks\n  2. Trust all and continue\n  3. Continue without trusting them\n\n  Press enter to confirm or esc to go back";
    const CODEX_FORM: &str =
        "  Field 1/1\n  Which folder?\n\n  › \n\n  enter to submit | esc to cancel";
    const CODEX_ASK: &str = "  Pick one.\n\n  › 1. One\n    2. Two\n\n  tab to add notes | enter to submit answer | esc to interrupt";
    const ANTIGRAVITY_MODELS: &str = "Switch Model\n\n> Gemini 4 Carbon  medium\n  Gemini 4 Neon    high\n\nKeyboard: ↑/↓ Navigate  ←/→ Effort  enter Select  esc Go Back\n                                 Gemini 4 Carbon · medium";
    /// With a Claude model and without a mode. A choice of this menu starts as its last row does.
    const ANTIGRAVITY_CLAUDE_MODELS: &str = "Switch Model\n\n> Gemini 4 Carbon\n  Claude Opus 5.5 (High)\n\nKeyboard: ↑/↓ Navigate  enter Select  esc Go Back\n\n                                 Claude Opus 5.5 (High)";
    const ANTIGRAVITY_ASK: &str = "Which part first?\n\n> 1. The lid\n  2. The base\n\n↑/↓ navigate · 1-2 select · enter confirm · esc dismiss\nesc to cancel         auto · Gemini 4 Carbon · medium";

    fn menus() -> Vec<(ProviderKind, String)> {
        let mut menus: Vec<(ProviderKind, String)> = [
            (ClaudeCode, samples::CLAUDE_LIMIT_MENU),
            (ClaudeCode, samples::CLAUDE_FOLDER_QUESTION),
            (ClaudeCode, samples::CLAUDE_COMMAND_APPROVAL),
            (ClaudeCode, samples::CLAUDE_ACCOUNT_COPY_QUESTION),
            (ClaudeCode, samples::CLAUDE_ACCOUNT_COPY_CONFIRM),
            (ClaudeCode, CLAUDE_PLAN),
            (ClaudeCode, CLAUDE_PLAN_WITH_EDITOR),
            (ClaudeCode, CLAUDE_ASK),
            (ClaudeCode, CLAUDE_SEARCH),
            (Codex, samples::CODEX_RATE_WARNING),
            (Codex, samples::CODEX_FOLDER_QUESTION),
            (Codex, CODEX_HOOKS),
            (Codex, CODEX_FORM),
            (Codex, CODEX_ASK),
            (Antigravity, samples::ANTIGRAVITY_FOLDER_QUESTION),
            (Antigravity, samples::ANTIGRAVITY_COMMAND_APPROVAL),
            (Antigravity, ANTIGRAVITY_MODELS),
            (Antigravity, ANTIGRAVITY_CLAUDE_MODELS),
            (Antigravity, ANTIGRAVITY_ASK),
        ]
        .map(|(provider, menu)| (provider, menu.to_owned()))
        .into();
        menus.push((Antigravity, samples::antigravity_pro_picker()));
        menus
    }

    #[test]
    fn a_menu_waits_however_much_of_it_is_off_the_screen() {
        for (provider, menu) in menus() {
            for cols in [120, 80, 60, 40, 30] {
                let drawn = narrowed(&menu, cols);
                let pointer = drawn
                    .iter()
                    .position(|row| row.trim_start().starts_with(['❯', '›', '>']))
                    .expect("a pointer");
                for hidden in 0..=pointer {
                    assert!(
                        menu_waits(provider, &drawn[hidden..], cols),
                        "{provider:?} at {cols} columns without {hidden} rows:\n{menu}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_menu_with_an_editor_under_it_is_history() {
        for (provider, menu) in menus() {
            for editor in match provider {
                ClaudeCode => [samples::CLAUDE_IDLE, samples::CLAUDE_WORKING],
                Codex => [samples::CODEX_IDLE, samples::CODEX_WORKING],
                crate::ProviderKind::Grok => [samples::GROK_IDLE, samples::GROK_WORKING],
                Antigravity => [samples::ANTIGRAVITY_IDLE, samples::ANTIGRAVITY_WORKING],
            } {
                let mut screen = rows(&menu);
                screen.extend(rows(editor));
                assert!(!menu_waits(provider, &screen, 60), "{menu}\n{editor}");
            }
        }
    }

    #[test]
    fn a_screen_without_keys_for_an_answer_does_not_wait() {
        for (provider, screen) in [
            (ClaudeCode, samples::CLAUDE_LIMIT_WAIT),
            (ClaudeCode, "❯ Sort the parts.\n⏺ Done."),
            (
                ClaudeCode,
                "❯ 1. Sort the parts.\n⏺ Done.\nShowing detailed transcript · ctrl+o to toggle",
            ),
            // What the person sent stands at the left edge.
            (
                ClaudeCode,
                "❯ 1. Sort the parts.\n  2. Count the parts.\nShowing detailed transcript · ctrl+o to toggle",
            ),
            // One choice is a list, and two pointers are a conversation.
            (ClaudeCode, " ❯ 1. Sort the parts."),
            (ClaudeCode, " ❯ 1. Sort the parts.\n ❯ 2. Count the parts."),
            (ClaudeCode, "   1. Sort the parts.\n   2. Count the parts."),
            // A person reads this. Nothing waits for an answer.
            (ClaudeCode, "  Usage: 40 percent.\n\n  Esc to close"),
            (Codex, samples::CODEX_USAGE_LIMIT),
            // Codex goes on with what the person types.
            (Codex, samples::CODEX_RECAP_CARD),
            (
                Codex,
                "• Press enter to continue\n› Go on\n  GPT-6 high · ~/work\n  ← for agents",
            ),
            // A draft of two lines.
            (
                Codex,
                "› 1. Sort the parts.\n  2. Count the parts.\n\n  GPT-6 high · ~/work",
            ),
            (
                Codex,
                "/ T R A N S C R I P T /\n› 1. Sort the parts.\n ↑/↓ to scroll   pgup/pgdn to page   home/end to jump\n q to quit   esc to edit prev   enter to edit message",
            ),
            (
                Antigravity,
                "⣷  Generating...\nesc to cancel         auto · Gemini 4 Carbon · medium",
            ),
            (
                Antigravity,
                "  1. Sort the parts.\n  ↑/↓ to scroll (1-20 of 40)",
            ),
            (Antigravity, ""),
        ] {
            assert!(!menu_waits(provider, &rows(screen), 80), "{screen}");
        }
    }

    /// A narrow terminal wraps Antigravity's footer. The editor above it still has the
    /// keyboard.
    #[test]
    fn a_wrapped_footer_is_no_key_row() {
        let rule = "─".repeat(80);
        let list = "> 1. Sort the parts.\n  2. Count the parts.";
        for keys in ["esc to cancel", "? for shortcuts"] {
            for draft in [">", "> Go on", list] {
                let screen = format!(
                    "{list}\n● Done.\n{rule}\n{draft}\n{rule}\n{keys}  auto · Gemini 4 Carbon · medium"
                );
                for cols in 20..=80 {
                    let drawn = narrowed(&screen, cols);
                    assert!(
                        !menu_waits(Antigravity, &drawn, cols),
                        "{cols} columns:\n{}",
                        drawn.join("\n")
                    );
                }
            }
        }
    }

    #[test]
    fn a_menu_waits_in_either_pane_of_a_split() {
        let editor = "• Done.\n\n\n\n› Go on\n\n  GPT-6.2-Astra high · ~/work";
        let menu =
            "  Allow the tool?\n\n› 1. Allow\n  2. Cancel\n\n  enter to submit | esc to cancel\n ";
        for (left, right) in [(editor, menu), (menu, editor), (editor, editor)] {
            let screen: Vec<String> = left
                .lines()
                .zip(right.lines())
                .map(|(left, right)| format!("{left:<40}│{right:<39}"))
                .collect();
            assert_eq!(
                menu_waits(Codex, &screen, 80),
                left == menu || right == menu,
                "{}",
                screen.join("\n")
            );
        }
    }
}
