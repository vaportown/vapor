// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code's questions when it resumes a conversation another account started.
//!
//! Claude Code records which account started a conversation. Resumed on a profile signed in
//! to a different account, as it is after Vapor moves a session to another harness, the
//! client asks two questions before it shows the conversation:
//!
//! ```text
//! ▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
//!   This session belongs to another account
//!
//!   Started as    another account
//!   Logged in as  user@example.com
//!
//!   ❯ Exit Claude Code
//!     Change login
//!     Copy to user@example.com and continue
//!
//!
//!   Enter to confirm · Esc to exit
//! ```
//!
//! and, once the copy is chosen:
//!
//! ```text
//! ▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
//!   Copy this session to user@example.com?
//!
//!   Continuing this conversation in a new account shares its history, including the
//!   files that Claude read, with that account.
//!
//!     Continue
//!   ❯ Go Back
//!
//!
//!   Enter to confirm · Esc to cancel
//! ```
//!
//! Continuing copies the conversation to the signed-in account under a new conversation
//! id; the original stays with the account that started it.
//!
//! A reading is structural, like the folder question's: the dialog is the last block on the
//! screen, under a rule drawn across the terminal, with its key hint at the foot, exactly
//! the client's own choices in their order, one pointer, and the same account named
//! wherever the dialog names it. A dialog that is quoted in a conversation, cut off at the
//! terminal's edge, worded differently or offering anything else reads as `None`.
//!
//! [`AccountCopyQuestion::next_step`] names one key at a time, as for the folder question:
//! Enter only while the pointer is drawn on the copying choice, never on "Change login".
//! Before answering, check [`AccountCopyQuestion::copies_to`] against the account the
//! profile is signed in to.

use crate::folder_question::FolderStep;
use crate::rows::{
    eq_norm_compact_rows, eq_norm_hint_rows, eq_norm_words, indent, reach, strip_prefix_ci,
    strip_prefix_norm_words, strip_suffix_ci, text_width,
};
use crate::screen::VtScreen;

/// Which of the two questions is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountCopyStage {
    /// "This session belongs to another account": exit, change login, or copy.
    OtherAccount,
    /// "Copy this session to …?": continue or go back.
    ConfirmCopy,
}

/// One of Claude Code's questions about a conversation another account started, as
/// currently displayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCopyQuestion {
    pub stage: AccountCopyStage,
    /// The account the conversation would be copied to, as the dialog names it. On the
    /// first question its "Logged in as" row and its copying choice name the same one.
    pub login: String,
    /// Index of the choice the pointer is on.
    pub selected: usize,
    /// Index of the choice that copies the conversation and continues.
    pub accept: usize,
    /// How many choices the question offers.
    pub choice_count: usize,
}

impl AccountCopyQuestion {
    /// The next key toward copying the conversation. One key at a time: read the redrawn
    /// screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.accept) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }

    /// Whether the account the dialog copies to is `login`, ignoring ASCII case. An empty
    /// `login` is nobody.
    #[must_use]
    pub fn copies_to(&self, login: &str) -> bool {
        let login = login.trim();
        !login.is_empty() && self.login.eq_ignore_ascii_case(login)
    }
}

/// The question `screen` is waiting on. `None` unless the screen ends in exactly one of
/// the two dialogs, fully drawn, between frames ([`VtScreen::frame_complete`]) and drawn at
/// its current width ([`VtScreen::drawn_since_resize`]).
#[must_use]
pub fn read_account_copy_question(screen: &VtScreen) -> Option<AccountCopyQuestion> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read(&screen.visible_lines(), Some(screen.cols()))
}

/// The question that `lines`, the whole of a terminal `cols` wide, are waiting on. A row
/// that reaches the last column may have been cut off, and is not read.
#[must_use]
pub fn read_account_copy_question_lines(
    lines: &[String],
    cols: usize,
) -> Option<AccountCopyQuestion> {
    read(lines, Some(cols))
}

const OTHER_TITLE: &str = "This session belongs to another account";
const OTHER_HINT: &str = "Enter to confirm · Esc to exit";
const CONFIRM_HINT: &str = "Enter to confirm · Esc to cancel";
const EXIT_LABEL: &str = "Exit Claude Code";
const CHANGE_LABEL: &str = "Change login";
const COPY_OPENS: &str = "Copy to";
const COPY_ENDS: &str = "and continue";
const LOGIN_LABEL: &str = "Logged in as";
const CONFIRM_OPENS: &str = "Copy this session to";
const CONTINUE_LABEL: &str = "Continue";
const BACK_LABEL: &str = "Go Back";
const POINTER: char = '❯';
/// Rows searched above the choices for the dialog's rule.
const RULE_REACH: usize = 40;
/// A narrow terminal wraps the key hint. More rows than this is not the hint.
const HINT_ROWS: usize = 3;
/// A long account name wraps the copying choice. More rows than this is not one choice.
const COPY_ROWS: usize = 6;
/// Longest account name read, in bytes.
const LOGIN_CHARS: usize = 320;

/// `text` without any whitespace, so a row the client wrapped compares as the row it
/// would have drawn on a wider terminal.
fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// A rule drawn across the terminal from its first column: one rule character repeated.
fn is_full_rule(row: &str) -> bool {
    let mut chars = row.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '▔' | '─') && row.chars().count() >= 8 && chars.all(|c| c == first)
}

/// The session's title set into a rule: `──────── A title ─`. A long title leaves only the
/// last dash.
fn is_title_rule(row: &str) -> bool {
    row.strip_suffix(" ─")
        .is_some_and(|rest| !rest.trim_matches(['─', ' ']).is_empty())
}

/// A row drawn as a rule from any column, or a pointer: neither belongs inside the dialog's
/// text.
fn foreign_inside(row: &str) -> bool {
    row.contains(POINTER) || row.chars().filter(|c| matches!(c, '▔' | '─')).count() >= 8
}

/// An account's email address as the dialog prints it: one `@` with a name on each side,
/// in the characters an address is written with. Anything else, a question mark or a word
/// run on from the next sentence included, is not read as an account.
fn plausible_login(login: &str) -> bool {
    login.len() <= LOGIN_CHARS
        && login.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-' | '%' | '\'')
        })
        && login
            .split_once('@')
            .is_some_and(|(name, host)| !name.is_empty() && !host.is_empty() && !host.contains('@'))
}

/// The email address in an account's name as the dialog prints it, without whitespace. An
/// organization with a name of its own follows the address in parentheses.
fn address(account: &str) -> Option<&str> {
    let login = match account.split_once('(') {
        Some((login, organization)) => {
            organization
                .strip_suffix(')')
                .filter(|name| !name.is_empty())?;
            login
        }
        None => account,
    };
    plausible_login(login).then_some(login)
}

/// The rows of one block, `start..end`, joined without whitespace.
fn compact_rows(rows: &[&str], start: usize, end: usize) -> String {
    rows[start..end].iter().map(|row| compact(row)).collect()
}

pub(crate) fn read(lines: &[String], columns: Option<usize>) -> Option<AccountCopyQuestion> {
    // Most screens show no pointer at all. Those are left before anything is allocated.
    if !lines.iter().any(|line| line.contains(POINTER)) {
        return None;
    }
    let rows: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
    let blank = |row: usize| rows[row].trim().is_empty();
    let bottom = (0..rows.len()).rev().find(|row| !blank(*row))?;
    // Without its fullscreen screen, Claude Code draws the session's title rule directly
    // under the dialog.
    let title_rule = bottom
        .checked_sub(1)
        .filter(|above| !blank(*above) && is_title_rule(rows[bottom]));
    let last = title_rule.unwrap_or(bottom);

    // The key hint is the last block, at most a few rows that a narrow terminal wrapped.
    let hint_start = (0..last)
        .rev()
        .find(|row| blank(*row))
        .map_or(0, |row| row + 1);
    if last + 1 - hint_start > HINT_ROWS {
        return None;
    }
    let stage = if eq_norm_hint_rows(&rows[hint_start..=last], OTHER_HINT) {
        AccountCopyStage::OtherAccount
    } else if eq_norm_hint_rows(&rows[hint_start..=last], CONFIRM_HINT) {
        AccountCopyStage::ConfirmCopy
    } else {
        return None;
    };

    // The choices are the block above the hint, after at least one blank row.
    let choices_end = (0..hint_start).rev().find(|row| !blank(*row))?;
    if choices_end + 1 == hint_start {
        return None;
    }
    let choices_start = (0..choices_end)
        .rev()
        .find(|row| blank(*row))
        .map_or(0, |row| row + 1);
    let pointer_rows: Vec<usize> = (choices_start..=choices_end)
        .filter(|row| rows[*row].contains(POINTER))
        .collect();
    let [pointer] = pointer_rows[..] else {
        return None;
    };
    // The pointer and a space, then the label; every other row sets its text where the
    // pointed label starts.
    let pad = indent(rows[pointer]);
    let pointed = rows[pointer][pad..]
        .strip_prefix(POINTER)?
        .strip_prefix(' ')?;
    if pointed.starts_with(' ') {
        return None;
    }
    let mut labels = Vec::with_capacity(choices_end + 1 - choices_start);
    for (row, text) in rows
        .iter()
        .enumerate()
        .take(choices_end + 1)
        .skip(choices_start)
    {
        if row == pointer {
            labels.push(pointed);
        } else if indent(text) == pad + 2 {
            labels.push(&text[pad + 2..]);
        } else {
            return None;
        }
    }
    let selected_row = pointer - choices_start;
    let (account_choice, selected, accept, choice_count) = match stage {
        AccountCopyStage::OtherAccount => {
            // Exit, change login, then the copy, which a long name can wrap.
            let copy_rows = labels.len().checked_sub(2)?;
            if !(1..=COPY_ROWS).contains(&copy_rows)
                || !eq_norm_words(labels[0], EXIT_LABEL)
                || !eq_norm_words(labels[1], CHANGE_LABEL)
                || strip_prefix_norm_words(labels[2], COPY_OPENS).is_none()
                || selected_row > 2
            {
                return None;
            }
            let copy: String = labels[2..].iter().map(|label| compact(label)).collect();
            let account = strip_prefix_ci(&copy, &compact(COPY_OPENS))
                .and_then(|rest| strip_suffix_ci(rest, &compact(COPY_ENDS)))?
                .to_owned();
            (Some(account), selected_row, 2, 3)
        }
        AccountCopyStage::ConfirmCopy => {
            if labels.len() != 2
                || !eq_norm_words(labels[0], CONTINUE_LABEL)
                || !eq_norm_words(labels[1], BACK_LABEL)
            {
                return None;
            }
            (None, selected_row, 0, 2)
        }
    };

    // The dialog's own rule, with nothing drawn as a rule or a pointer between it and the
    // choices. The title sits right under it.
    let rule = (choices_start.saturating_sub(RULE_REACH)..choices_start)
        .rev()
        .find(|row| foreign_inside(rows[*row]))
        .filter(|row| is_full_rule(rows[*row]))?;
    // Both rules span the terminal.
    if title_rule.is_some() && text_width(rows[bottom]) != text_width(rows[rule]) {
        return None;
    }
    let title = rule + 1;
    if title >= choices_start || blank(title) {
        return None;
    }
    // Every row of the dialog's text is set in by its padding at least.
    if (title..choices_start).any(|row| !blank(row) && indent(rows[row]) < pad) {
        return None;
    }
    let title_end = (title..choices_start)
        .find(|row| blank(*row))
        .unwrap_or(choices_start);
    if (title..title_end).any(|row| indent(rows[row]) != pad) {
        return None;
    }
    let account = match stage {
        AccountCopyStage::OtherAccount => {
            if !eq_norm_compact_rows(&rows[title..title_end], OTHER_TITLE) {
                return None;
            }
            // Exactly one "Logged in as" row, at the padding. Its value can wrap onto rows
            // set in further, up to the next blank row or the next row at the padding.
            let logged_in: Vec<usize> = (title_end..choices_start)
                .filter(|row| {
                    indent(rows[*row]) == pad
                        && strip_prefix_ci(&rows[*row][pad..], LOGIN_LABEL)
                            .is_some_and(|rest| rest.starts_with(' '))
                })
                .collect();
            let [at] = logged_in[..] else {
                return None;
            };
            let value_end = (at + 1..choices_start)
                .find(|row| blank(*row) || indent(rows[*row]) <= pad)
                .unwrap_or(choices_start);
            let mut account = compact(&rows[at][pad + LOGIN_LABEL.len()..]);
            account.push_str(&compact_rows(&rows, at + 1, value_end));
            if account_choice.as_deref() != Some(account.as_str()) {
                return None;
            }
            account
        }
        AccountCopyStage::ConfirmCopy => {
            let heading = compact_rows(&rows, title, title_end);
            strip_prefix_ci(&heading, &compact(CONFIRM_OPENS))?
                .strip_suffix('?')?
                .to_owned()
        }
    };
    if (title..choices_start).any(|row| foreign_inside(rows[row]))
        || columns.is_some_and(|width| (title..=last).any(|row| reach(rows[row]) >= width))
    {
        return None;
    }
    Some(AccountCopyQuestion {
        stage,
        login: address(&account)?.to_owned(),
        selected,
        accept,
        choice_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";
    const LOGIN: &str = "user@example.com";

    fn screen(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    /// The conversation a limit stopped, as it shows above the dialog, with the client's
    /// own offer of paid usage in it.
    const CONVERSATION: [&str; 6] = [
        "✻ Baked for 17s · done 12:42 AM",
        "",
        "❯ is the app ready?",
        "  ⎿  You've hit your weekly limit · resets Dec 14 at 1am",
        "     /upgrade or /usage-credits to finish what you’re working on.",
        "",
    ];

    /// The first question, as Claude Code drew it, with the pointer on `pointer`.
    fn other_account(pointer: usize) -> Vec<String> {
        let copy = format!("Copy to {LOGIN} and continue");
        let logged_in = format!("  Logged in as  {LOGIN}");
        let labels = [EXIT_LABEL, CHANGE_LABEL, copy.as_str()];
        let choices: Vec<String> = labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                if i == pointer {
                    format!("  ❯ {label}")
                } else {
                    format!("    {label}")
                }
            })
            .collect();
        let mut rows = screen(&CONVERSATION[..5]);
        rows.extend(screen(&[
            RULE,
            "  This session belongs to another account",
            "",
            "  Started as    another account",
            &logged_in,
            "",
        ]));
        rows.extend(choices);
        rows.extend(screen(&[
            "",
            "",
            "  Enter to confirm · Esc to exit",
            "",
            "",
        ]));
        rows
    }

    /// The second question, with the pointer on "Continue" or on "Go Back".
    fn confirm_copy(on_continue: bool) -> Vec<String> {
        let question = format!("  Copy this session to {LOGIN}?");
        let (first, second) = if on_continue {
            ("  ❯ Continue", "    Go Back")
        } else {
            ("    Continue", "  ❯ Go Back")
        };
        let mut rows = screen(&CONVERSATION[..5]);
        rows.extend(screen(&[
            RULE,
            &question,
            "",
            "  Continuing this conversation in a new account shares its history, including the",
            "  files that Claude read, with that account.",
            "",
            first,
            second,
            "",
            "",
            "  Enter to confirm · Esc to cancel",
        ]));
        rows
    }

    fn reading(rows: &[String]) -> Option<(AccountCopyStage, String, usize, usize, usize)> {
        read(rows, Some(120)).map(|q| (q.stage, q.login, q.selected, q.accept, q.choice_count))
    }

    fn row_with(rows: &[String], text: &str) -> usize {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("no row has {text}"))
    }

    #[test]
    fn both_questions_are_read_with_the_account_they_copy_to() {
        let first = reading(&other_account(0)).unwrap();
        assert_eq!(
            first,
            (AccountCopyStage::OtherAccount, LOGIN.to_string(), 0, 2, 3)
        );
        let second = reading(&confirm_copy(false)).unwrap();
        assert_eq!(
            second,
            (AccountCopyStage::ConfirmCopy, LOGIN.to_string(), 1, 0, 2)
        );
        // Without the width nothing is known about the edge, and the reading is the same.
        assert!(read(&other_account(0), None).is_some());
    }

    #[test]
    fn lowercase_key_hints_are_read() {
        let mut first = other_account(0);
        let hint = row_with(&first, "Enter to confirm");
        first[hint] = "  enter to confirm · esc to exit".into();
        assert_eq!(
            reading(&first),
            Some((AccountCopyStage::OtherAccount, LOGIN.to_string(), 0, 2, 3))
        );

        let mut second = confirm_copy(false);
        let hint = row_with(&second, "Enter to confirm");
        second[hint] = "  enter to confirm · esc to cancel".into();
        assert_eq!(
            reading(&second),
            Some((AccountCopyStage::ConfirmCopy, LOGIN.to_string(), 1, 0, 2))
        );
    }

    /// Both questions as the classic renderer draws them: a thin rule, and the title rule
    /// directly under the key hint.
    fn under_a_title(mut rows: Vec<String>, title: &str) -> Vec<String> {
        let rule = row_with(&rows, RULE);
        rows[rule] = "─".repeat(60);
        let bottom = rows.iter().rposition(|row| !row.is_empty()).unwrap();
        rows.truncate(bottom + 1);
        let dashes = 60 - text_width(title) - 2;
        rows.push(format!(
            "{} {title} ─",
            "─".repeat(dashes.saturating_sub(1))
        ));
        rows
    }

    #[test]
    fn the_sessions_title_may_stand_under_the_dialog() {
        // A long title leaves no dash before it.
        let long = "Fix the upload test that only fails on slow machine… (Branch)";
        let long: String = long.chars().skip(4).collect();
        for title in ["Branched session (Branch)", long.as_str()] {
            let first = under_a_title(other_account(2), title);
            let second = under_a_title(confirm_copy(false), title);
            assert_eq!(text_width(first.last().unwrap()), 60, "{title}");
            assert_eq!(
                reading(&first),
                Some((AccountCopyStage::OtherAccount, LOGIN.into(), 2, 2, 3))
            );
            assert_eq!(
                reading(&second),
                Some((AccountCopyStage::ConfirmCopy, LOGIN.into(), 1, 0, 2))
            );
        }
    }

    #[test]
    fn only_a_title_rule_as_wide_as_the_dialog_may_stand_under_it() {
        let titled = under_a_title(confirm_copy(false), "Branched session (Branch)");
        let last = titled.len() - 1;
        for other in [
            // Narrower or wider than the dialog's own rule.
            "──────── Branched session (Branch) ─".to_owned(),
            format!("─{}", titled[last]),
            // A rule without a title, and a title without its last dash.
            "─".repeat(60),
            titled[last].trim_end_matches(['─', ' ']).to_owned(),
            // A row of text, and the editor's prompt.
            "  Some text".to_owned(),
            "❯".to_owned(),
        ] {
            let mut rows = titled.clone();
            rows[last] = other;
            assert_eq!(reading(&rows), None, "{:?}", rows[last]);
        }
        // The client leaves no row between the two, and draws nothing below.
        let mut rows = titled.clone();
        rows.insert(last, String::new());
        assert_eq!(reading(&rows), None);
        let mut rows = titled;
        rows.push("❯".to_owned());
        assert_eq!(reading(&rows), None);
    }

    #[test]
    fn an_organization_after_the_address_is_not_part_of_it() {
        let named = |rows: Vec<String>, name: &str| -> Vec<String> {
            let account = format!("{LOGIN} ({name})");
            rows.iter()
                .map(|row| row.replace(LOGIN, &account))
                .collect()
        };
        for name in ["Example", "Robin's Organization", "R&D (Example), Inc."] {
            assert_eq!(
                reading(&named(other_account(1), name)),
                Some((AccountCopyStage::OtherAccount, LOGIN.into(), 1, 2, 3)),
                "{name}"
            );
            assert_eq!(
                reading(&named(confirm_copy(true), name)),
                Some((AccountCopyStage::ConfirmCopy, LOGIN.into(), 0, 0, 2)),
                "{name}"
            );
        }
        // Without a name, or without its end, it isn't what the client prints.
        for account in [format!("{LOGIN} ()"), format!("{LOGIN} (Example")] {
            let rows = |rows: Vec<String>| -> Vec<String> {
                rows.iter()
                    .map(|row| row.replace(LOGIN, &account))
                    .collect()
            };
            assert_eq!(reading(&rows(other_account(1))), None, "{account}");
            assert_eq!(reading(&rows(confirm_copy(true))), None, "{account}");
        }
        // Both rows of the first question name the same account.
        let mut rows = named(other_account(2), "Example");
        let choice = row_with(&rows, "and continue");
        rows[choice] = rows[choice].replace("(Example)", "(Another)");
        assert_eq!(reading(&rows), None);
    }

    #[test]
    fn the_keys_walk_to_the_copy_and_never_press_change_login() {
        use FolderStep::{Confirm, MoveDown, MoveUp};
        let step = |rows: Vec<String>| read(&rows, Some(120)).unwrap().next_step();
        assert_eq!(step(other_account(0)), MoveDown);
        // On "Change login" the next key moves on; Enter is never offered there.
        assert_eq!(step(other_account(1)), MoveDown);
        assert_eq!(step(other_account(2)), Confirm);
        assert_eq!(step(confirm_copy(false)), MoveUp);
        assert_eq!(step(confirm_copy(true)), Confirm);
    }

    #[test]
    fn the_account_is_compared_without_case_and_never_empty() {
        let question = read(&other_account(0), None).unwrap();
        assert!(question.copies_to("User@Example.com"));
        assert!(question.copies_to(" user@example.com "));
        assert!(!question.copies_to("other@example.com"));
        assert!(!question.copies_to(""));
        assert!(!question.copies_to("user@example.co"));
    }

    #[test]
    fn a_narrow_terminal_wraps_the_title_the_account_and_the_hint() {
        let long = "someone.with.a.rather.long.name@example.com";
        let rows = screen(&[
            RULE,
            "  This session belongs to another",
            "  account",
            "",
            "  Started as    another account",
            "  Logged in as  someone.with.a.rather.",
            "                long.name@example.com",
            "",
            "  ❯ Exit Claude Code",
            "    Change login",
            "    Copy to someone.with.a.rather.",
            "    long.name@example.com and",
            "    continue",
            "",
            "",
            "  Enter to confirm · Esc to",
            "  exit",
        ]);
        let question = read(&rows, Some(40)).unwrap();
        assert_eq!(question.login, long);
        assert_eq!(question.selected, 0);

        let rows = screen(&[
            RULE,
            "  Copy this session to",
            "  someone.with.a.rather.long.name@example.com?",
            "",
            "  Continuing this conversation in a new",
            "  account shares its history.",
            "",
            "    Continue",
            "  ❯ Go Back",
            "",
            "",
            "  Enter to confirm · Esc to",
            "  cancel",
        ]);
        let question = read(&rows, Some(50)).unwrap();
        assert_eq!(question.login, long);
        assert_eq!(question.stage, AccountCopyStage::ConfirmCopy);
    }

    #[test]
    fn the_first_question_names_one_account_or_none_is_read() {
        let live = other_account(0);
        let login = row_with(&live, "Logged in as");
        let copy = row_with(&live, "Copy to");
        for (row, text) in [
            (login, "  Logged in as  other@example.com"),
            (login, "  Logged in as"),
            (login, "  Logged in as  user@example.com extra"),
            (login, "  Signed in as  user@example.com"),
            (copy, "    Copy to other@example.com and continue"),
            (copy, "    Copy to user@example.com"),
            (copy, "    Copy to  and continue"),
            (copy, "    Copy to user@example.com and continue forever"),
            (copy, "    Copy user@example.com and continue"),
        ] {
            let mut rows = live.clone();
            rows[row] = text.into();
            assert_eq!(reading(&rows), None, "{text}");
        }
        // Two rows that say who is logged in.
        let mut twice = live.clone();
        twice.insert(login, "  Logged in as  user@example.com".into());
        assert_eq!(reading(&twice), None);
    }

    #[test]
    fn exactly_the_clients_choices_in_their_order() {
        let live = other_account(0);
        let exit = row_with(&live, "Exit Claude Code");
        for (row, text) in [
            (exit, "  ❯ Exit"),
            (exit + 1, "    Change account"),
            (exit + 1, "    Log in again"),
            (exit, "  ❯ 1. Exit Claude Code"),
            (exit, "  > Exit Claude Code"),
            (exit, "   ❯ Exit Claude Code"),
            (exit + 1, "   Change login"),
            (exit + 1, "     Change login"),
        ] {
            let mut rows = live.clone();
            rows[row] = text.into();
            assert_eq!(reading(&rows), None, "{text}");
        }
        // Swapped, missing or extra choices.
        let mut swapped = live.clone();
        swapped.swap(exit + 1, exit + 2);
        assert_eq!(reading(&swapped), None);
        let mut missing = live.clone();
        missing.remove(exit + 1);
        assert_eq!(reading(&missing), None);
        let mut extra = live.clone();
        extra.insert(exit + 3, "    Copy and bypass permissions".into());
        assert_eq!(reading(&extra), None);
        let mut above = live.clone();
        above.insert(exit, "    Keep both accounts".into());
        assert_eq!(reading(&above), None);
        // Two pointers, or none.
        let mut two = live.clone();
        two[exit + 1] = "  ❯ Change login".into();
        assert_eq!(reading(&two), None);
        let mut none = live.clone();
        none[exit] = "    Exit Claude Code".into();
        assert_eq!(reading(&none), None);

        let confirm = confirm_copy(false);
        let first = confirm
            .iter()
            .position(|row| row.trim() == "Continue")
            .unwrap();
        for (row, text) in [
            (first, "    Continue and share everything"),
            (first, "    Yes"),
            (first + 1, "  ❯ Back"),
        ] {
            let mut rows = confirm.clone();
            rows[row] = text.into();
            assert_eq!(reading(&rows), None, "{text}");
        }
        let mut swapped = confirm.clone();
        swapped.swap(first, first + 1);
        assert_eq!(reading(&swapped), None);
    }

    #[test]
    fn the_dialog_is_the_last_block_under_its_own_rule() {
        let live = other_account(0);
        // Anything drawn under the hint: the dialog was answered, or is only quoted.
        let mut quoted = live.clone();
        quoted.extend(screen(&[
            "",
            "─────────────────",
            "❯ ",
            "─────────────────",
        ]));
        assert_eq!(reading(&quoted), None);
        let mut prompt = live.clone();
        prompt.push("me@host app %".into());
        assert_eq!(reading(&prompt), None);
        // No hint, another hint, or a hint right under the choices.
        let hint = row_with(&live, "Enter to confirm");
        let mut unhinted = live.clone();
        unhinted.truncate(hint);
        assert_eq!(reading(&unhinted), None);
        let mut other = live.clone();
        other[hint] = "  Enter to confirm · Esc to cancel".into();
        assert_eq!(reading(&other), None);
        let mut tight = live.clone();
        tight.drain(hint - 2..hint);
        assert_eq!(reading(&tight), None);

        let rule = row_with(&live, "▔▔▔");
        // A short terminal scrolled the rule away.
        assert_eq!(reading(&live[rule + 1..]), None);
        // Another rule or pointer between the rule and the choices.
        for between in [
            "  ────────────────────",
            "  ❯ Something else",
            "  ▔▔▔▔▔▔▔▔▔▔",
        ] {
            let mut rows = live.clone();
            rows.insert(rule + 3, between.into());
            assert_eq!(reading(&rows), None, "{between}");
        }
        // The title is right under the rule, at the padding, in the client's words.
        let mut spaced = live.clone();
        spaced.insert(rule + 1, String::new());
        assert_eq!(reading(&spaced), None);
        for title in [
            "  This session belongs to another user",
            "   This session belongs to another account",
            "  This session belongs to another account!",
        ] {
            let mut rows = live.clone();
            rows[rule + 1] = title.into();
            assert_eq!(reading(&rows), None, "{title}");
        }
        // A rule set in from the edge is not the dialog's.
        let mut inset = live.clone();
        inset[rule] = format!("  {RULE}");
        assert_eq!(reading(&inset), None);
        // The rule the client draws for its folder question does as well.
        let mut dashed = live.clone();
        dashed[rule] = "─".repeat(60);
        assert!(reading(&dashed).is_some());
    }

    #[test]
    fn a_row_at_the_terminals_edge_may_have_been_cut_off() {
        let live = other_account(2);
        let widest = live
            .iter()
            .skip(row_with(&live, "▔▔▔") + 1)
            .map(|row| reach(row.trim_end()))
            .max()
            .unwrap();
        assert!(read(&live, Some(widest + 1)).is_some());
        assert!(read(&live, Some(widest)).is_none());
    }

    #[test]
    fn the_second_question_names_its_account_in_its_question() {
        let live = confirm_copy(false);
        let question = row_with(&live, "Copy this session");
        for text in [
            "  Copy this session to ?",
            "  Copy this session to user@example.com",
            "  Move this session to user@example.com?",
            "  Copy this session to user@example.com? Or not?",
        ] {
            let mut rows = live.clone();
            rows[question] = text.into();
            assert_eq!(reading(&rows), None, "{text}");
        }
    }

    #[test]
    fn nothing_is_read_from_rows_that_are_not_the_dialog() {
        assert_eq!(read(&[], Some(80)), None);
        assert_eq!(read(&screen(&["", "❯"]), Some(80)), None);
        assert_eq!(read(&screen(&["❯ Exit Claude Code"]), Some(80)), None);
        // The folder question has the same frame and hint, and is not this one.
        assert_eq!(
            read(
                &screen(&[
                    "────────────────────────────────────────",
                    " Accessing workspace:",
                    "",
                    " /work/app",
                    "",
                    " Quick safety check: Is this a project you trust?",
                    "",
                    " ❯ No, exit",
                    "   Yes, I trust this folder",
                    "",
                    " Enter to confirm · Esc to cancel",
                ]),
                Some(80),
            ),
            None
        );
    }
}
