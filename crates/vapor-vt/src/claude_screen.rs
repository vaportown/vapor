// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code screens, recognised by where their rows sit.
//!
//! A terminal can show any sentence: an agent quotes a dialog, a transcript scrolls past, a
//! person pastes one into a draft. Nothing here asks whether a phrase is visible. A live
//! folder question is the last block on the screen, and a live composer sits between two
//! rules above the client's status rows. Text that is merely displayed has neither shape.
//!
//! [`crate::VtScreen`] keeps characters, and which of them are in dim ink: no other ink and no
//! cursor shape. A reader that had them could check a little more. Each place where such a check
//! is missing says so, and why the reading is still safe.

use std::borrow::Cow;
use std::ops::Range;

use crate::rows::{
    above_title_rule, contains_ci, eq_norm_compact_rows, eq_norm_hint_rows, eq_norm_words,
    eq_norm_words_iter, hint_clauses, indent, is_blank, is_decorative, is_dialog_hint,
    is_frame_rule, is_hint_separator, is_title_rule, menu_option, norm_char, reach, split_once_ci,
    split_once_norm, strip_box_frame, strip_prefix_norm, strip_prefix_norm_words,
    strip_suffix_norm, text_width,
};

/// The client's own accepting choices, for a folder and for the repository it is part of. An
/// accepting choice on the screen's last row is read only with one of these labels, because
/// that row may not be drawn to its end yet.
pub(super) const ACCEPT_LABEL: &str = "Yes, I trust this folder";
pub(super) const ACCEPT_REPOSITORY: &str = "Yes, I trust this repository";
/// What stands before the session's folder when it lies outside the repository's root, as a
/// worktree can.
const OPENED_FROM: &str = "Opened from";
/// What stands above the repository's root when the question is about a folder in it.
const PART_OF: &str = "This folder is part of the repository at:";
/// The bar in front of each row of a name that needs more than one.
const NAME_BAR: &str = "│ ";
/// The client's question under the folder. A compact layout sets it right below the folder.
const QUESTION_PREFIX: &str = "Quick safety check:";
/// Pointers a menu of the client's can show beside its selected choice.
const POINTERS: [char; 3] = ['❯', '›', '>'];
/// The folder question's own pointer.
const FOLDER_POINTER: char = '❯';
/// Rows searched above the choices for the dialog's rule. The body can list several
/// warnings.
const RULE_REACH: usize = 40;
/// A long folder name wraps. More rows than this is not a folder name.
const FOLDER_ROWS: usize = 8;
/// What the declining choice may say after "no".
const DECLINES: [&[&str]; 7] = [
    &[],
    &["exit"],
    &["quit"],
    &["exit", "claude"],
    &["exit", "claude", "code"],
    &["quit", "claude"],
    &["quit", "claude", "code"],
];
/// What the accepting choice grants, after "yes" and an optional "i".
const GRANTS: [&str; 3] = ["trust", "proceed", "continue"];
/// What the accepting choice may name after its grant, and what the answer then covers. It
/// names nothing past what the question shows.
const GRANTED: [(&[&str], Covers); 13] = [
    (&[], Covers::Folder),
    (&["this", "folder"], Covers::Folder),
    (&["the", "folder"], Covers::Folder),
    (&["this", "directory"], Covers::Folder),
    (&["the", "directory"], Covers::Folder),
    (&["this", "workspace"], Covers::Folder),
    (&["the", "workspace"], Covers::Folder),
    (&["this", "project"], Covers::Folder),
    (&["the", "project"], Covers::Folder),
    (&["it"], Covers::Folder),
    (&["this", "repository"], Covers::Repository),
    (&["the", "repository"], Covers::Repository),
    (
        &["this", "folder", "and", "its", "repository"],
        Covers::Both,
    ),
];
/// The keys a row under the choices may name.
const KEYS: [&str; 5] = ["enter", "esc", "escape", "return", "tab"];
const ARROWS: [char; 4] = ['↑', '↓', '←', '→'];
/// Rows the client can draw below the composer: a status line, the mode, running agents.
const STATUS_ROWS: usize = 24;
const DRAFT_ROWS: usize = 40;
/// A task list can sit between the progress row and the composer.
const ACTIVITY_ROWS: usize = 16;

/// What an accepting choice covers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Covers {
    /// The folder the question shows. In a narrow terminal the client leaves out that it is
    /// also the repository around it, and only the text above the choices says so.
    Folder,
    /// The repository whose root the question shows.
    Repository,
    /// The folder, and the repository it is part of.
    Both,
}

/// The folder question as Claude Code draws it.
pub(crate) struct FolderReading {
    /// The session's folder. A question about the repository around it can leave it out.
    pub folder: Option<String>,
    /// The root of the repository, when the answer covers one.
    pub repository: Option<String>,
    pub selected: usize,
    pub accept: usize,
}

/// Whether `next`, a trimmed row, can carry on the paragraph that `row` ends in a terminal
/// `columns` wide. The client pads its text by a column on each side and wraps a paragraph
/// only where its next word does not fit, so a row with room left for that word ended its
/// paragraph.
pub(crate) fn wraps_onto(row: &str, next: &str, columns: usize) -> bool {
    let word = next.split(' ').next().unwrap_or_default();
    text_width(row.trim()) + 1 + text_width(word) > columns.saturating_sub(2 * indent(row))
}

/// A row drawn as a rule, from any column and with any text set into it.
fn drawn_as_rule(row: &str) -> bool {
    let dashes = row.chars().filter(|c| *c == '─').count();
    dashes >= 8 && dashes * 2 >= row.chars().filter(|c| !c.is_whitespace()).count()
}

/// One of the folder question's two choices.
struct FolderChoice<'a> {
    selected: bool,
    /// Where the choice's number, or its label when it has none, starts.
    column: usize,
    number: Option<usize>,
    label: &'a str,
}

/// A row read as a choice: spaces, the pointer and one space when the choice is selected,
/// "1. " or "2. " when the choices are numbered, then the label.
fn folder_choice(row: &str) -> Option<FolderChoice<'_>> {
    let mut body = row.trim_start_matches(' ');
    let mut column = row.len() - body.len();
    let mut selected = false;
    if let Some(rest) = body.strip_prefix(FOLDER_POINTER) {
        body = rest.strip_prefix(' ')?;
        selected = true;
        column += 2;
    }
    let (number, label) = match body.split_at_checked(3) {
        Some(("1. ", label)) => (Some(1), label),
        Some(("2. ", label)) => (Some(2), label),
        _ => (None, body),
    };
    (!label.is_empty() && !label.starts_with(' ')).then_some(FolderChoice {
        selected,
        column,
        number,
        label,
    })
}

/// A choice's words in lower case, with the punctuation of a sentence left out. `None` when
/// the choice has any other character: a digit, a symbol, or a letter outside ASCII, which
/// includes every letter that only looks like an ASCII one.
fn choice_words(label: &str) -> Option<Vec<String>> {
    let allowed = |c: char| c.is_ascii_alphabetic() || matches!(c, ' ' | ',' | '.' | '\'' | '’');
    label.chars().all(allowed).then(|| {
        label
            .split(' ')
            .map(|word| {
                word.chars()
                    .filter(char::is_ascii_alphabetic)
                    .collect::<String>()
                    .to_ascii_lowercase()
            })
            .filter(|word| !word.is_empty())
            .collect()
    })
}

/// The declining choice: "no", and at most an exit from the client.
fn declines(words: &[String]) -> bool {
    words.split_first().is_some_and(|(no, rest)| {
        no == "no"
            && DECLINES
                .iter()
                .any(|after| rest.iter().map(String::as_str).eq(after.iter().copied()))
    })
}

/// The accepting choice: "yes", an optional "i", a grant, and at most the folder or the
/// repository it is for.
fn accepts(words: &[String]) -> Option<Covers> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (yes, rest) = words.split_first()?;
    let rest = rest.strip_prefix(&["i"][..]).unwrap_or(rest);
    let (grant, named) = rest.split_first()?;
    if *yes != "yes" || !GRANTS.contains(grant) {
        return None;
    }
    GRANTED
        .iter()
        .find(|(name, _)| *name == named)
        .map(|(_, covers)| *covers)
}

/// Whether a row starts with a folder name, with or without the bar in front.
fn names_a_path(row: &str) -> bool {
    let text = row.trim_start();
    text.strip_prefix(NAME_BAR)
        .unwrap_or(text)
        .starts_with(['/', '~'])
}

/// The names from the row `start` on, and the row after them: a folder or a root, and under
/// it at most "Opened from" with the session's folder. A name has one row, or all of them
/// have a bar in front of every row. `margin` is the width of a full row.
fn names_at(rows: &[&str], start: usize, margin: usize) -> (Vec<String>, usize) {
    let padding = indent(rows[start]);
    let barred = |at: usize| {
        rows.get(at)
            .filter(|row| indent(row) == padding)
            .and_then(|row| row[padding..].strip_prefix(NAME_BAR))
    };
    let opened = |text: &str| {
        text.strip_prefix(OPENED_FROM)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    let mut names: Vec<String> = Vec::new();
    let mut end = start;
    while let Some(text) = barred(end) {
        match names.last_mut() {
            Some(name) if !opened(text) => {
                // A row short of a full one ended at a word boundary.
                if text_width(rows[end - 1]) < margin {
                    name.push(' ');
                }
                name.push_str(text);
            }
            _ => names.push(text.to_owned()),
        }
        end += 1;
    }
    if names.is_empty() {
        names.push(rows[start].trim_start().to_owned());
        end += 1;
        if let Some(row) = rows.get(end)
            && opened(row.trim_start())
        {
            names.push(row.trim_start().to_owned());
            end += 1;
        }
    }
    (names, end)
}

/// Whether a row under the choices names a key that answers them.
fn names_a_key(row: &str) -> bool {
    row.contains(ARROWS)
        || row
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| KEYS.iter().any(|key| word.eq_ignore_ascii_case(key)))
}

/// Whether a row has a word that starts with "trust", in any case.
fn says_trust(row: &str) -> bool {
    row.split(|c: char| !c.is_alphanumeric()).any(|word| {
        word.get(..5)
            .is_some_and(|start| start.eq_ignore_ascii_case("trust"))
    })
}

/// The folder question, when it is what the terminal is waiting on. `columns` is the
/// terminal's width, when it is known.
///
/// The reader is strict about what is granted and tolerant about how the question is
/// introduced. The dialog is the last thing on the screen: a rule, a title in any words, the
/// folder, a body that asks about trust, two choices next to each other, and at most one
/// row that names a key. Between the rule and the choices there is no other rule and no
/// other pointer. One choice declines and the other trusts or proceeds, each in a few
/// allowed words, and the accepting one names nothing past the folder and the repository the
/// question shows. An answer that covers a repository is read only together with its root. A
/// choice or a hint that reaches the terminal's last column may have been cut off, and the
/// screen is not read.
///
/// No ink is read here or in the reader this is ported from: the question is recognised by
/// its rows alone.
pub(crate) fn folder_question(lines: &[String], columns: Option<usize>) -> Option<FolderReading> {
    let lines = above_title_rule(lines);
    // Most screens have no pointer on a choice. Those are left before anything is allocated.
    let lowest = lines
        .iter()
        .rposition(|line| line.contains(FOLDER_POINTER))?;
    folder_choice(lines[lowest].trim_end()).filter(|choice| choice.selected)?;
    let rows: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
    let blank = |row: usize| rows[row].trim().is_empty();
    let last = (0..rows.len()).rev().find(|row| !blank(*row))?;
    // The lowest pointer on the screen is on one of the two choices.
    let pointer = (0..=last)
        .rev()
        .find(|row| rows[*row].contains(FOLDER_POINTER))?;
    let chosen = folder_choice(rows[pointer]).filter(|choice| choice.selected)?;
    let column = chosen.column;
    let choice_at = |row: usize| {
        rows.get(row)
            .and_then(|text| folder_choice(text))
            .filter(|choice| choice.column == column)
    };
    let (first, choices) = match (
        pointer.checked_sub(1).and_then(choice_at),
        choice_at(pointer + 1),
    ) {
        (Some(above), None) => (pointer - 1, [above, chosen]),
        (None, Some(below)) => (pointer, [chosen, below]),
        // One choice, or two beside the pointer.
        _ => return None,
    };
    let second = first + 1;
    if choices.iter().all(|choice| choice.selected)
        || first.checked_sub(1).and_then(choice_at).is_some()
        || choice_at(second + 1).is_some()
    {
        return None;
    }
    let mut below = (second + 1..=last).filter(|row| !blank(*row));
    let hint = match (below.next(), below.next()) {
        (None, _) => None,
        (Some(hint), None) if names_a_key(rows[hint]) => Some(hint),
        _ => return None,
    };
    if let Some(columns) = columns
        && [first, second]
            .into_iter()
            .chain(hint)
            .any(|row| reach(rows[row]) >= columns)
    {
        return None;
    }
    let [one, two] = &choices;
    let words = [choice_words(one.label)?, choice_words(two.label)?];
    let (accept, covers) = match (accepts(&words[0]), accepts(&words[1])) {
        (None, Some(covers)) if declines(&words[0]) => (1, covers),
        (Some(covers), None) if declines(&words[1]) => (0, covers),
        _ => return None,
    };
    // With nothing drawn under it, the last row may not be drawn to its end yet.
    if hint.is_none()
        && accept == 1
        && ![ACCEPT_LABEL, ACCEPT_REPOSITORY]
            .iter()
            .any(|label| eq_norm_words(two.label, label))
    {
        return None;
    }
    // The dialog's own rule, with no other rule and no other pointer between it and the
    // choices.
    let rule = (first.saturating_sub(RULE_REACH)..first)
        .rev()
        .find(|row| drawn_as_rule(rows[*row]) || rows[*row].contains(FOLDER_POINTER))
        .filter(|row| is_frame_rule(rows[*row], '─'))?;
    let names_a_folder = |row: usize| names_a_path(rows[row]);
    let title = rule + 1;
    if title >= first || blank(title) || names_a_folder(title) {
        return None;
    }
    // A title that wraps stays title. The folder is the first row after it that starts
    // with a folder name.
    let after_title = (title..first)
        .find(|row| blank(*row) || names_a_folder(*row))
        .unwrap_or(first);
    let start = (after_title..first).find(|row| names_a_folder(*row))?;
    // A compact layout sets the folder right under the title and the question right under
    // the folder. There a row with room left for the next row's first word ended the name.
    let compact = (start == after_title).then(|| text_width(rows[rule]));
    let padding = indent(rows[start]);
    let right_margin = columns
        .unwrap_or_else(|| text_width(rows[rule]))
        .saturating_sub(padding);
    let barred = |row: usize| rows[row].trim_start().starts_with(NAME_BAR.trim_end());
    let (folder, mut repository, end) = if covers == Covers::Repository || barred(start) {
        let (names, end) = names_at(&rows[..first], start, right_margin);
        let mut names = names.into_iter();
        let name = names.next();
        let opened = match names.next() {
            Some(row) => Some(row.strip_prefix(OPENED_FROM)?.trim_start().to_owned()),
            None => None,
        };
        if names.next().is_some() {
            return None;
        }
        match (covers, opened) {
            (Covers::Repository, opened) => (opened, name, end),
            (_, None) => (name, None, end),
            (_, Some(_)) => return None,
        }
    } else {
        // Older clients wrap the session's folder without a bar.
        let mut end = start;
        let mut name = String::new();
        while end < first.min(start + FOLDER_ROWS) {
            let text = rows[end].trim();
            if text.is_empty()
                || strip_prefix_norm_words(text, QUESTION_PREFIX).is_some()
                || (end > start
                    && compact.is_some_and(|width| !wraps_onto(rows[end - 1], text, width)))
            {
                break;
            }
            // Only the screen's indentation is padding. A space within a path names a
            // different folder. A second folder has no place under this choice.
            if indent(rows[end]) < padding
                || (end > start && strip_prefix_norm_words(text, OPENED_FROM).is_some())
            {
                return None;
            }
            // A row short of the wrapping column ended at a word boundary.
            if end > start && text_width(rows[end - 1]) < right_margin {
                name.push(' ');
            }
            // `padding` leading bytes of this row are spaces, so the cut is on a boundary.
            name.push_str(&lines[end].trim_end_matches(' ')[padding..]);
            end += 1;
        }
        if end == start
            || (end == start + FOLDER_ROWS
                && end < first
                && !blank(end)
                && strip_prefix_norm_words(rows[end], QUESTION_PREFIX).is_none())
        {
            return None;
        }
        (Some(name), None, end)
    };
    // Under the names there is only the client's text. When the answer covers more than the
    // folder, that text ends with the root of the repository, in one row or with bars.
    let mut root = first..first;
    if let Some(at) = (end..first).find(|row| names_a_folder(*row) || barred(*row)) {
        let above = rows[end..at].iter().flat_map(|row| row.split_whitespace());
        let introduces = PART_OF.split_whitespace();
        if covers == Covers::Repository
            || !above
                .rev()
                .take(introduces.clone().count())
                .eq(introduces.rev())
        {
            return None;
        }
        let (names, after) = names_at(&rows[..first], at, right_margin);
        if names.len() != 1 || (after..first).any(|row| names_a_folder(row) || barred(row)) {
            return None;
        }
        repository = names.into_iter().next();
        root = at..after;
    }
    let mut text = (title..first).filter(|row| !(start..end).contains(row) && !root.contains(row));
    let speaks_of_one = |row: usize| contains_ci(rows[row], "repository");
    if repository.is_none() && (covers != Covers::Folder || text.clone().any(speaks_of_one)) {
        return None;
    }
    // A name that reaches the last column may have been cut off.
    if columns.is_some_and(|width| {
        (start..end)
            .filter(|row| row + 1 == end || barred(*row))
            .chain(root.clone())
            .any(|row| reach(lines[row].trim_end_matches(' ')) >= width)
    }) {
        return None;
    }
    // Only Codex shortens a folder name with an ellipsis.
    if [&folder, &repository]
        .into_iter()
        .flatten()
        .any(|name| name.contains('…') || !name.starts_with(['/', '~']))
        || !text.any(|row| says_trust(rows[row]))
    {
        return None;
    }
    // Older clients number both choices, in the order they are drawn. The numbers are only
    // checked: the caller is never handed a digit to type.
    if !matches!((one.number, two.number), (Some(1), Some(2)) | (None, None)) {
        return None;
    }
    Some(FolderReading {
        folder,
        repository,
        selected: usize::from(two.selected),
        accept,
    })
}

/// The client's input box, when it is the last interactive thing on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Composer {
    /// No draft: an empty prompt row.
    pub empty: bool,
    /// The draft is, word for word, one of the client's own placeholders for an empty
    /// editor: the row and column of its first letter. The client keeps its insertion
    /// point there. After the same words typed by a person, the insertion point is at
    /// their end.
    pub placeholder: Option<(usize, usize)>,
    /// The client shows a turn in progress.
    pub working: bool,
    /// The current status takes precedence over an earlier inline refusal.
    pub limit_notice: Option<ClaudeLimitNotice>,
}

fn is_rule(line: &str) -> bool {
    let line = line.trim_end();
    let dashes = line.chars().filter(|c| *c == '─').count();
    // A session name can be set into the rule.
    line.starts_with("────")
        && dashes >= 8
        && dashes * 2 >= line.chars().filter(|c| !c.is_whitespace()).count()
}

/// A copy's title can replace every dash but the last one. The row still
/// spans the editor and sits directly above the prompt, even before a turn.
fn titled_rule(top: &str, prompt: &str, bottom: &str) -> bool {
    prompt.strip_prefix(' ').unwrap_or(prompt).starts_with('❯') && is_title_rule(top, bottom)
}

fn is_pointer_row(line: &str) -> bool {
    line.trim_start()
        .strip_prefix(POINTERS)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// `· Generating… (42s · ↓ 1.2k tokens)`: a spinner glyph, the activity, an ellipsis. The
/// glyph changes from frame to frame.
#[must_use]
pub fn claude_progress_row(line: &str) -> bool {
    let mut chars = line.chars();
    let Some(glyph) = chars.next() else {
        return false;
    };
    let other = ['⏺', '⎿', '│', '─'].contains(&glyph) || POINTERS.contains(&glyph);
    if other || glyph.is_alphanumeric() || glyph.is_whitespace() {
        return false;
    }
    let Some((activity, after)) = chars
        .as_str()
        .strip_prefix(' ')
        .and_then(|rest| rest.split_once('…'))
    else {
        return false;
    };
    !activity.is_empty()
        && !activity.starts_with(' ')
        && activity.chars().count() <= 80
        && (after.trim().is_empty() || after.starts_with(" ("))
}

/// The words that open the notice Claude Code draws under its composer when a usage limit
/// stops the session. They are the client's own: the provider's settings change only the
/// waiting row under them.
const LIMIT_NOTICE: &str = "Usage limit reached";

/// Rows under the notice that belong to it: its waiting row, which can wrap once.
const LIMIT_NOTICE_ROWS: usize = 2;

/// Claude can keep working when it starts spending credits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeLimitNotice {
    Refusal,
    /// Claude is spending credits or will do so automatically after its included wrap-up.
    UsageCredits,
}

impl ClaudeLimitNotice {
    #[must_use]
    pub fn using_credits(self) -> bool {
        self == Self::UsageCredits
    }
}

impl crate::VtScreen {
    /// A refusal can arrive with a pasted draft. Keep that draft in the
    /// editor without classifying the screen as ready for a login switch.
    #[must_use]
    pub fn claude_draft_at_limit(&self) -> bool {
        self.frame_complete()
            && self.drawn_since_resize()
            && composer(&rows(self))
                .is_some_and(|editor| !editor.empty && editor.limit_notice.is_some())
    }

    /// Read the notice separately from keyboard state. A menu offering credits
    /// does not mean Claude will continue on paid usage.
    #[must_use]
    pub fn claude_limit_notice(&self) -> Option<ClaudeLimitNotice> {
        if !self.frame_complete() || !self.drawn_since_resize() {
            return None;
        }
        let editor = composer(&rows(self))?;
        editor.limit_notice.filter(|notice| {
            notice.using_credits()
                || (!editor.working && (editor.empty || editor.placeholder == Some(self.cursor())))
        })
    }

    /// Whether Claude has said that it pays with credits, and waits at an empty editor. A turn can
    /// run out of sight behind the transcript of an agent, or while the list of agents has the
    /// keys.
    #[must_use]
    pub fn claude_rests_on_credits(&self) -> bool {
        self.frame_complete()
            && self.drawn_since_resize()
            && composer(&rows(self)).is_some_and(|editor| {
                !editor.working
                    && editor.limit_notice == Some(ClaudeLimitNotice::UsageCredits)
                    && (editor.empty || editor.placeholder == Some(self.cursor()))
            })
    }

    /// Whether the editor is empty, and what is typed goes to somebody else than the conversation:
    /// to the agent whose transcript is open, to the person's team, or into the list of agents
    /// under the editor. Nothing for the conversation may be typed there, also when a limit has
    /// stopped the session.
    #[must_use]
    pub fn claude_writes_elsewhere(&self) -> bool {
        if !self.frame_complete() || !self.drawn_since_resize() {
            return false;
        }
        let lines = self.visible_lines();
        match own_words(self, &lines).map(|(row, at)| &lines[row][at..]) {
            Some(words) if pointed_agent(self, &lines).is_some() => !begin_like(words, &COMES_BACK),
            Some(words) => begin_like(words, &ELSEWHERE),
            None => {
                pointed_agent(self, &lines).is_some()
                    && composer_bounds(&lines)
                        .is_some_and(|(top, bottom, _)| holds_nothing(&lines[top + 1..bottom]))
            }
        }
    }

    /// Whether the keys go to the list of agents under the editor, whatever stands in that. Enter
    /// opens the marked agent, or the conversation itself.
    #[must_use]
    pub fn claude_lists_agents(&self) -> bool {
        self.frame_complete()
            && self.drawn_since_resize()
            && pointed_agent(self, &self.visible_lines()).is_some()
    }

    /// Whether the screen shows the transcript of an agent, or the chat of the person's team, and not
    /// the conversation. Escape stops that agent there, and never the conversation's own turn.
    #[must_use]
    pub fn claude_shows_agent(&self) -> bool {
        if !self.frame_complete() || !self.drawn_since_resize() {
            return false;
        }
        let lines = self.visible_lines();
        own_words(self, &lines).is_some_and(|(row, at)| begin_like(&lines[row][at..], &ELSEWHERE))
            || agent_open_in_list(&lines)
    }

    /// The same rows as `client_rows`, and whether the keys go to an agent,
    /// its list, or the team. Read the recipient before removing a menu mark
    /// or an editor hint. An agent's draft can hide the hint entirely.
    #[must_use]
    pub fn claude_rows_and_agent_focus(&self) -> (Vec<String>, bool) {
        rows_and_focus(self)
    }

    /// Whether the person put a draft aside with Ctrl+S and hasn't sent it since. Claude puts it
    /// back into the editor after the next prompt, and a menu can hide it there. So only an empty
    /// editor without the client's words says that it is gone. `None` when the screen doesn't tell.
    #[must_use]
    pub fn claude_draft_put_aside(&self) -> Option<bool> {
        if !self.frame_complete() || !self.drawn_since_resize() {
            return None;
        }
        let lines = rows(self);
        let (top, bottom, _) = composer_bounds(&lines)?;
        if above_editor(&lines, top, bottom).is_some_and(|(_, aside)| aside)
            || below_editor(&lines, bottom).1
        {
            return Some(true);
        }
        let editor = composer(&lines)?;
        (editor.empty || editor.placeholder == Some(self.cursor())).then_some(false)
    }
}

/// How Claude Code says that it goes on with credits.
const PAYS: [&str; 6] = [
    "Now using credits",
    "Now using usage credits",
    "You're now using usage credits",
    "Continuing with usage credits",
    "Now using extra usage",
    "You're now using extra usage",
];

/// What Claude Code 2.1.357 says at the right end of the row above the editor, two columns
/// before the edge, and whether it says last that a draft is put aside:
/// `Now using usage credits · draft stashed`. No row of a conversation stands there.
fn above_editor(lines: &[String], top: usize, bottom: usize) -> Option<(&str, bool)> {
    let row = lines.get(top.checked_sub(1)?)?.trim_end();
    if text_width(row) + 2 != text_width(lines[bottom].trim_end()) {
        return None;
    }
    let says = row.trim_start();
    let before =
        strip_suffix_norm(says, "draft stashed").and_then(|before| match before.trim_end() {
            "" => Some(""),
            before => before.strip_suffix(is_hint_separator),
        });
    Some(before.map_or((says, false), |before| (before.trim_end(), true)))
}

/// Whether that is the notice that the client pays. A narrow terminal cuts it off.
fn pays_above(notice: &str) -> bool {
    const SHORTEST: usize = "You're now using".len();
    using_credits(notice, None)
        || notice.strip_suffix('…').is_some_and(|cut| {
            PAYS.iter().any(|pays| {
                strip_prefix_norm(cut, pays).is_some()
                    || (cut.len() >= SHORTEST && strip_prefix_norm(pays, cut.trim_end()).is_some())
            })
        })
}

fn notice_body(row: &str) -> &str {
    let row = row.trim();
    row.strip_prefix('⚠').map_or(row, str::trim_start)
}

fn using_credits(row: &str, next: Option<&str>) -> bool {
    let mut parts = notice_body(row).split(is_hint_separator);
    let message = parts.next().unwrap_or_default();
    if eq_norm_words(message, LIMIT_NOTICE) {
        const WRAP_UP: &str = "brief included wrap-up, then usage credits";
        return parts.next().is_some_and(|detail| {
            eq_norm_words(detail, WRAP_UP)
                || next.is_some_and(|line| {
                    !is_blank(line) && eq_norm_compact_rows(&[detail, line], WRAP_UP)
                })
        }) && parts.next().is_none();
    }
    if !PAYS.iter().any(|pays| eq_norm_words(message, pays)) {
        return false;
    }
    parts.next().is_none_or(|reset| {
        parts.next().is_none()
            && ["Your 5-hour limit resets", "Your weekly limit resets"]
                .iter()
                .any(|prefix| {
                    strip_prefix_norm_words(reset, prefix)
                        .is_some_and(|when| !when.trim().is_empty())
                })
    })
}

fn status_notice(status: &[String]) -> Option<ClaudeLimitNotice> {
    let row = status.first()?;
    if limit_notice(row) {
        Some(ClaudeLimitNotice::Refusal)
    } else {
        using_credits(row, status.get(1).map(String::as_str))
            .then_some(ClaudeLimitNotice::UsageCredits)
    }
}

/// The same two things in the client's classic renderer, which says them below the editor: whether
/// it pays, and whether a draft is put aside. They stand at the right end of its row of modes and
/// keys, or in a narrow terminal on rows of their own under that. A single column can lie between
/// the two sides. The words about a draft stand last, in the last row, and all others end before
/// them. Nothing of a conversation stands there.
fn below_editor(lines: &[String], bottom: usize) -> (bool, bool) {
    const STASHED: &str = " · draft stashed";
    let rows = || lines[bottom + 1..].iter().map(|row| row.trim_end());
    let ends = |row: &str, at: usize, words: &str| {
        row.chars().count() == at
            && strip_suffix_norm(row, words).is_some_and(|before| before.ends_with(' '))
    };
    let edge = (lines[bottom].trim_end().chars().count()).saturating_sub(2);
    let aside = rows().any(|row| ends(row, edge, "draft stashed"));
    let edge = edge.saturating_sub(if aside { STASHED.chars().count() } else { 0 });
    let pays = rows()
        .map(|row| strip_suffix_norm(row, STASHED).unwrap_or(row))
        .any(|row| PAYS.iter().any(|pays| ends(row, edge, pays)));
    (pays, aside)
}

/// What the client says about itself around the editor, whatever its conversation says.
fn live_notice(lines: &[String], top: usize, bottom: usize) -> Option<ClaudeLimitNotice> {
    status_notice(&lines[bottom + 1..]).or_else(|| {
        let above = above_editor(lines, top, bottom);
        (above.is_some_and(|(notice, _)| pays_above(notice)) || below_editor(lines, bottom).0)
            .then_some(ClaudeLimitNotice::UsageCredits)
    })
}

/// Claude Code's notice that a usage limit stopped this session, as the client draws it on
/// the first row under its composer: a warning sign, its own words and the reset time when
/// it knows it. A notice that says more, a wrap-up that is still running or work continuing
/// at lower priority, does not stop the session.
fn limit_notice(row: &str) -> bool {
    let row = notice_body(row);
    strip_prefix_norm_words(row, LIMIT_NOTICE).is_some_and(|rest| {
        let rest = rest.trim_start();
        if rest.is_empty() {
            return true;
        }
        let again = strip_prefix_norm_words(rest, "again");
        let Some(detail) = again
            .unwrap_or(rest)
            .trim_start()
            .strip_prefix(is_hint_separator)
        else {
            return false;
        };
        let has_time = |prefix| {
            strip_prefix_norm_words(detail, prefix)
                .is_some_and(|when| !when.trim().is_empty() && !when.chars().any(is_hint_separator))
        };
        (again.is_none() && has_time("limit resets"))
            || has_time("set to continue automatically at")
    })
}

/// A key the notice's waiting row offers besides Esc, which cancels the client's own wait.
/// Any other key answers a question, such as the client's offer to continue after the
/// reset.
fn waiting_row_hint(row: &str) -> bool {
    match split_once_norm(row, "esc to cancel") {
        Some((before, after)) => is_dialog_hint(before) || is_dialog_hint(after),
        None => is_dialog_hint(row),
    }
}

fn inline_gutter_body(row: &str) -> Option<(usize, &str)> {
    let lead = indent(row);
    if lead > 4 {
        return None;
    }
    let after_mark = row[lead..].strip_prefix('⎿')?;
    let body = after_mark.trim_start();
    (!body.is_empty() && body.len() < after_mark.len()).then_some((lead, body.trim_end()))
}

/// Maximum physical rows a single wrapped `⎿` inline limit notice can occupy across a
/// narrow terminal pane (two sentences such as the reset time and the `/usage-credits` line).
const INLINE_LIMIT_ROWS: usize = 6;

fn matches_inline_limit_words(first: &str, cont: &[String]) -> bool {
    if cont.is_empty() && limit_notice(first) {
        return true;
    }
    // Some refusals give no reset time. Match the whole response, including wrapped rows.
    let words = first
        .split_whitespace()
        .chain(cont.iter().flat_map(|row| row.split_whitespace()));
    if [
        "You've hit your limit",
        "You've hit your usage limit",
        "You've hit your session limit",
        "You've hit your org's monthly spend limit · contact your admin to increase it",
        "You've hit your channel's monthly spend limit.",
        "You're out of usage credits · /usage-credits to buy more",
        "You're out of usage credits. Switch to another model",
        "You're out of usage credits. /model to switch models.",
        "You're out of extra usage",
        "Your organization is out of usage credits. Contact your admin to add more.",
        "Your organization is out of usage credits for Claude Code · Ask your billing team to add credits",
        "Your organization is out of usage credits for Claude Code · Add credits",
        "The organization you're using is out of usage credits for Claude Code · Whoever manages its billing can add credits",
    ].iter().any(|text| eq_norm_words_iter(words.clone(), text)) {
        return true;
    }
    let Some(rest) = strip_prefix_norm_words(first, "You've hit your") else {
        return false;
    };
    let has =
        |needle: &str| contains_ci(rest, needle) || cont.iter().any(|row| contains_ci(row, needle));
    has("limit")
        && (has("resets") || has("/upgrade") || has("/usage-credits") || has("/extra-usage"))
}

/// Single-line status chrome Claude Code draws on the row touching the composer's top rule
/// (installed-update notices, clipboard hints, or effort badges).
fn is_composer_top_banner(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(['⏺', '❯', '›', '>', '⎿', '─', '•', '∷'])
    {
        return false;
    }
    (trimmed.starts_with(['✔', '✓']) && contains_ci(trimmed, "/restart"))
        || (contains_ci(trimmed, "image in clipboard") && contains_ci(trimmed, "to paste"))
        || (trimmed.chars().any(is_hint_separator) && contains_ci(trimmed, "/effort"))
}

/// Claude uses the same gutter for a tool's output and its own refusal. Follow
/// wrapped rows back to the start of the answer or tool call. An earlier gutter
/// already holds that tool's result, so the next one can be a new refusal. The
/// person's own shell command starts with "!" and prints into that gutter too.
fn follows_answer_or_tool_call(before: &[String]) -> bool {
    for row in before.iter().rev().filter(|row| !is_blank(row)) {
        let body = row.trim_start();
        if body.starts_with(['⏺', '●', '•']) || row.starts_with("! ") {
            return true;
        }
        if body.starts_with(['⎿', '❯', '›', '>']) || indent(row) == 0 {
            break;
        }
    }
    false
}

/// The editor leaves only a few rows below the refusal. A menu can leave a
/// whole pane of blank rows. In either case only one helper status can follow.
fn last_inline_limit(above: &[String], tail_rows: usize) -> Option<&[String]> {
    let mut rows = above
        .iter()
        .enumerate()
        .rev()
        .take(tail_rows)
        .filter(|(_, row)| !is_blank(row));
    let (mut end, row) = rows.next()?;
    if waiting_for_helpers(row) {
        end = rows.next()?.0;
    }
    let earliest = end.saturating_sub(INLINE_LIMIT_ROWS - 1);
    for start in (earliest..=end).rev() {
        if let Some((lead, body)) = inline_gutter_body(&above[start]) {
            let cont = &above[start + 1..=end];
            let cont_valid = cont.iter().all(|row| {
                let trimmed = row.trim();
                let row_indent = indent(row);
                !trimmed.is_empty()
                    && row_indent >= lead + 2
                    && row_indent <= lead + 6
                    && !trimmed.starts_with(['⏺', '❯', '›', '>', '⎿', '─', '•', '∷', '…'])
                    && !contains_ci(trimmed, "ctrl+o to expand")
            });
            return (cont_valid
                && matches_inline_limit_words(body, cont)
                && !follows_answer_or_tool_call(&above[..start]))
            .then_some(&above[start..=end]);
        }
        if is_blank(&above[start]) {
            return None;
        }
    }
    None
}

/// The main turn can stop while Claude waits for background work to finish.
/// This status starts at the left margin, unlike a quoted line in a reply.
fn waiting_for_helpers(row: &str) -> bool {
    let Some((count, what)) = row
        .trim_end()
        .strip_prefix("✻ Waiting for ")
        .and_then(|rest| rest.split_once(' '))
    else {
        return false;
    };
    match count.parse::<u32>() {
        Ok(1) => matches!(
            what,
            "background agent to finish" | "dynamic workflow to finish"
        ),
        Ok(2..) => matches!(
            what,
            "background agents to finish" | "dynamic workflows to finish"
        ),
        _ => false,
    }
}

/// Claude Code's inline `⎿` refusal above an idle editor. Only the client's
/// own banner and background status can stand between them.
fn inline_limit_notice(above: &[String]) -> Option<&[String]> {
    let above = match above.split_last() {
        Some((banner, rest)) if is_composer_top_banner(banner) => rest,
        _ => above,
    };
    last_inline_limit(above, 4)
}

/// What Claude Code draws in its empty editor after a request fails. Another try can cure
/// the first (a dropped connection, an overloaded or failed server). After the second the
/// person has to fix something, such as the sign-in, and after the third the conversation
/// holds too much for one request. The last is from earlier clients. Like the welcome
/// example, each stands in for an empty draft.
const FAILURE_HINTS: [&str; 4] = [
    "Send a message to try again",
    "Once fixed, send a message",
    "Run /rewind to go back",
    "Resend your message to try again",
];

/// What Claude Code draws in its empty editor while it holds messages for the running turn. The
/// model gets them with the next tool result, or as the next prompt.
const HELD_HINTS: [&str; 2] = [
    "Press up to edit queued messages",
    "Press up to edit queued messages, Enter to send them now",
];

/// Whether `prompt` is one of [`HELD_HINTS`]. A narrow terminal cuts it off at the edge. Without
/// ink these can be the person's words, so only a running turn makes them the client's.
fn held_hint(prompt: &str) -> bool {
    const LEAST: &str = "Press up to edit queued";
    editor_text(prompt).is_some_and(|text| {
        HELD_HINTS.iter().any(|hint| match text.strip_suffix('…') {
            Some(cut) => {
                strip_prefix_norm(cut, LEAST).is_some() && strip_prefix_norm(hint, cut).is_some()
            }
            None => eq_norm_words(text, hint),
        })
    })
}

/// What stands behind Claude Code's mark. It sets a no-break space after the mark, and older
/// clients drew a plain one.
fn editor_text(prompt: &str) -> Option<&str> {
    prompt
        .strip_prefix('❯')
        .and_then(|rest| rest.strip_prefix([' ', '\u{a0}']))
        .map(str::trim_end)
}

/// One of Claude Code's own placeholders for an empty editor: the welcome example or a
/// failure hint.
///
/// This is for a client that draws without ink, such as one with `NO_COLOR`. [`rows`] leaves the
/// client's words out by their dim ink, whatever they say. The client holds its insertion point on
/// the placeholder's first letter, where typing the same words would never leave it.
/// [`Composer::placeholder`] says where that is, and only a reader that knows the cursor
/// counts the placeholder as an empty editor.
fn placeholder(prompt: &str) -> bool {
    let Some(text) = editor_text(prompt) else {
        return false;
    };
    FAILURE_HINTS.iter().any(|hint| eq_norm_words(text, hint))
        || strip_prefix_norm(text, "Try \"")
            .and_then(|example| strip_suffix_norm(example, "\""))
            .is_some_and(|example| {
                !example.is_empty() && !example.chars().any(|c| norm_char(c) == '"')
            })
}

/// How the hint begins in an editor that writes to somebody else than the conversation: to the agent
/// whose transcript is open, also after it has finished, or to the person's team.
const ELSEWHERE: [&str; 2] = ["Message @", "Message the team in "];

/// How the client says that a message which the person takes back is about to come into the editor.
const COMES_BACK: [&str; 1] = ["Taking your message back"];

/// Whether the client's `words` begin like one of these. A narrow terminal cuts them off.
fn begin_like(words: &str, hints: &[&str]) -> bool {
    let words = words.trim_end();
    hints.iter().any(|hint| {
        words.starts_with(hint)
            || (words.strip_suffix('…')).is_some_and(|start| hint.starts_with(start))
    })
}

/// Where the client's own words begin in an empty editor: the row, and the byte in it. They are an
/// example, after a turn its suggestion for the next prompt, or during one its hint about messages
/// that it holds. It draws them in dim ink on one row, which it cuts off at the edge, and keeps the
/// cursor on the first letter, unless that is in the list of agents under the editor. The cursor
/// that it draws itself shows that letter in reverse video and without dim ink. Typed or pasted
/// text takes their place. Tab and the right arrow take them over, and then they have ordinary ink.
/// Dictated words are dim until they are final, but the cursor stands behind them.
fn own_words(screen: &crate::VtScreen, lines: &[String]) -> Option<(usize, usize)> {
    let (row, col) = screen.cursor();
    let (top, bottom, _) = composer_bounds(lines)?;
    let first = if row == top + 1 {
        col
    } else {
        pointed_agent(screen, lines)?;
        let mark = |c: &char| c.is_whitespace() || matches!(c, '❯' | '>');
        lines[top + 1].chars().take_while(mark).count()
    };
    words_from(screen, lines, top + 1..bottom, first)
}

/// Whether the `editor`'s rows show only the prompt mark.
fn holds_nothing(editor: &[String]) -> bool {
    editor.split_first().is_some_and(|(prompt, more)| {
        matches!(prompt.trim(), "❯" | ">") && more.iter().all(|row| is_blank(row))
    })
}

/// The mark and the first word of a row in the list of agents under the editor. The cursor can point
/// at it. The mark is filled for the transcript on the screen.
fn listed_agent(row: &str) -> Option<(&str, &str)> {
    let mut words = row.split_whitespace().skip_while(|word| *word == "❯");
    let mark = words.next().filter(|mark| ["◯", "⏺", "●"].contains(mark))?;
    Some((mark, words.next()?))
}

/// The rows under the editor that list the agents at work, below an empty one. The conversation is
/// always the first of them, as `main`, and in a low window it can be the only one. The client draws
/// a person's own status line, which can look the same, right under the editor.
fn listed_agents(lines: &[String]) -> Option<Range<usize>> {
    let (_, bottom, last) = composer_bounds(lines)?;
    agents_below(lines, bottom, last)
}

fn agents_below(lines: &[String], bottom: usize, last: usize) -> Option<Range<usize>> {
    let agent = |row: usize| listed_agent(&lines[row]);
    let main = (bottom + 2..=last).rfind(|&row| {
        is_blank(&lines[row - 1]) && agent(row).is_some_and(|(_, name)| name == "main")
    })?;
    let end = (main..=last)
        .take_while(|&row| agent(row).is_some())
        .last()?;
    Some(main..end + 1)
}

/// The row of that list with the cursor, which has the keys then. `↓` leads there from the editor,
/// and Enter opens an agent or the conversation without leaving the list.
fn pointed_agent(screen: &crate::VtScreen, lines: &[String]) -> Option<usize> {
    let (row, col) = screen.cursor();
    let points = |line: &String| is_pointer_row(line) && indent(line) == col;
    if !lines.get(row).is_some_and(points) {
        return None;
    }
    listed_agents(lines)?.contains(&row).then_some(row)
}

/// The screen without that list. Each agent shows its task there, which can say anything, and its
/// pointer belongs to no menu. This goes by the text alone, whatever has the keys.
pub(crate) fn without_agents(lines: &[String]) -> Cow<'_, [String]> {
    let Some(agents) = listed_agents(lines) else {
        return Cow::Borrowed(lines);
    };
    let mut lines = lines.to_vec();
    lines[agents].fill(String::new());
    Cow::Owned(lines)
}

/// Whether the words of the client stand from `col` on in the first of the `editor`'s rows, and
/// nothing in the others.
fn words_from(
    screen: &crate::VtScreen,
    lines: &[String],
    editor: Range<usize>,
    col: usize,
) -> Option<(usize, usize)> {
    let row = editor.start;
    let (at, first) = lines[row].char_indices().nth(col)?;
    let mark = &lines[row][..at];
    (matches!(mark.trim(), "❯" | ">")
        && mark.ends_with(char::is_whitespace)
        && first != ' '
        && (screen.dim_from(row, col) || screen.dim_from(row, col + 1))
        && lines[editor].iter().skip(1).all(|line| is_blank(line)))
    .then_some((row, at))
}

// The conversation has an empty mark when another transcript is open.
// A short window can leave the open agent itself out of the visible list.
fn agent_open_in_list(lines: &[String]) -> bool {
    listed_agents(lines)
        .is_some_and(|agents| listed_agent(&lines[agents.start]) == Some(("◯", "main")))
}

/// The rows of the screen without the client's [`own_words`], so that its editor reads as the empty
/// one it is. Two kinds stay, because nobody may type there for the conversation: a message that
/// comes back, and the hint of an editor that writes to somebody else. Once a limit has stopped the
/// session, nothing is lost in that one either, and [`crate::VtScreen::claude_writes_elsewhere`]
/// tells it apart.
///
/// The cursor can be in the list of agents under the editor. Its mark there belongs to no menu. At
/// a limit, or with an agent's hint in the editor, the screen reads as it does with the cursor in
/// the editor. Without either, the mark stays: the editor of the conversation is empty then and
/// doesn't get the keys, and the client doesn't show whether its turn runs.
pub(crate) fn rows(screen: &crate::VtScreen) -> Vec<String> {
    rows_and_focus(screen).0
}

fn rows_and_focus(screen: &crate::VtScreen) -> (Vec<String>, bool) {
    let mut lines = screen.visible_lines();
    let listed = pointed_agent(screen, &lines);
    let words = own_words(screen, &lines);
    let says = |hints: &[&str]| words.is_some_and(|(row, at)| begin_like(&lines[row][at..], hints));
    let (comes_back, elsewhere) = (says(&COMES_BACK), says(&ELSEWHERE));
    let agent_focus = listed.is_some() || elsewhere || agent_open_in_list(&lines);
    let limited = (elsewhere || listed.is_some())
        && composer_bounds(&lines)
            .is_some_and(|(top, bottom, _)| live_notice(&lines, top, bottom).is_some());
    if let Some((row, at)) = words
        && !comes_back
        && (limited || !elsewhere)
    {
        lines[row].truncate(at);
    }
    if let Some(row) = listed.filter(|_| limited || elsewhere) {
        lines[row] = lines[row].replacen(POINTERS, " ", 1);
    }
    (lines, agent_focus)
}

/// The composer's rows: the rule above the draft, the rule under it, and the screen's last
/// row with text.
pub(crate) fn composer_bounds(lines: &[String]) -> Option<(usize, usize, usize)> {
    let lines = above_title_rule(lines);
    let last = lines.iter().rposition(|l| !is_blank(l))?;
    let bottom = (last.saturating_sub(STATUS_ROWS)..=last)
        .rev()
        .find(|row| is_rule(&lines[*row]))?;
    let top = (bottom.saturating_sub(DRAFT_ROWS)..bottom)
        .rev()
        .find(|&row| {
            is_rule(&lines[row]) || titled_rule(&lines[row], &lines[row + 1], &lines[bottom])
        })?;
    Some((top, bottom, last))
}

/// Only the conversation above the editor contains the notice. A new
/// client can show that history before it has attempted its first turn.
pub fn claude_limit_in_history(lines: &[String]) -> bool {
    composer_bounds(lines).is_some_and(|(top, bottom, _)| {
        live_notice(lines, top, bottom).is_none() && inline_limit_notice(&lines[..top]).is_some()
    })
}

/// The composer at the bottom of a Claude Code screen: a prompt row between two rules, with
/// nothing below the second rule that takes an answer. While it is there the keyboard goes
/// to the draft, so the rows above it are conversation whatever they say.
///
/// Claude Code 2.1.332 and later no longer ask what to do at a usage limit. The session
/// keeps its composer, and the status rows under it say that the limit stopped it and when
/// the client will continue on its own:
///
/// ```text
///   ⚠ Usage limit reached · limit resets 10pm
///     Continuing automatically at 10pm · Esc to cancel · /usage-credits to continue now
/// ```
///
/// The notice is read on the first row under the composer, or as the client's `<synthetic>`
/// `⎿` limit response directly above an idle composer's top rule. That the client goes on
/// with credits is read above the composer too ([`pays_above`]), and at the right end of a row
/// below it ([`below_editor`]).
pub(crate) fn composer(lines: &[String]) -> Option<Composer> {
    composer_with_status(lines).map(|(editor, _)| editor)
}

pub(crate) fn composer_with_status(lines: &[String]) -> Option<(Composer, &[String])> {
    let (top, bottom, last) = composer_bounds(lines)?;
    let status = &lines[bottom + 1..=last];
    let status_limit_notice = status_notice(status);
    if status.iter().enumerate().any(|(row, l)| {
        is_pointer_row(l)
            || if status_limit_notice == Some(ClaudeLimitNotice::Refusal)
                && (1..=LIMIT_NOTICE_ROWS).contains(&row)
            {
                waiting_row_hint(l)
            } else {
                is_dialog_hint(l)
            }
    }) {
        return None;
    }
    let (prompt, more) = lines[top + 1..bottom].split_first()?;
    let prompt = prompt.strip_prefix(' ').unwrap_or(prompt);
    let mut chars = prompt.chars();
    let mark = chars.next().filter(|c| ['❯', '>', '!', '#'].contains(c))?;
    let draft = chars.as_str();
    // Claude Code sets a no-break space between its prompt mark and the draft.
    if !(draft.is_empty() || draft.starts_with(char::is_whitespace))
        || more
            .iter()
            .any(|l| !is_blank(l) && !l.starts_with(char::is_whitespace))
    {
        return None;
    }
    let single_line = matches!(mark, '❯' | '>') && more.iter().all(|l| is_blank(l));
    let empty = single_line && draft.trim().is_empty();
    // A task title under the editor can quote the client's progress hint.
    let agents = agents_below(lines, bottom, last);
    let working = status.iter().enumerate().any(|(row, l)| {
        !agents
            .as_ref()
            .is_some_and(|range| range.contains(&(bottom + 1 + row)))
            && split_once_norm(l, "esc to interrupt").is_some()
    }) || lines[top.saturating_sub(ACTIVITY_ROWS)..top]
        .iter()
        .rev()
        .find(|l| !is_blank(l) && !l.starts_with(char::is_whitespace) && !is_pointer_row(l))
        .is_some_and(|l| claude_progress_row(l));
    // One cell a character: the first letter follows the mark and its space.
    let ours = single_line && (placeholder(prompt) || (working && held_hint(prompt)));
    let placeholder = ours.then(|| {
        (
            top + 1,
            lines[top + 1].chars().count() - prompt.chars().count() + 2,
        )
    });
    // A paid continuation can leave the earlier refusal above the editor.
    let limit_notice = live_notice(lines, top, bottom).or_else(|| {
        (!working && inline_limit_notice(&lines[..top]).is_some())
            .then_some(ClaudeLimitNotice::Refusal)
    });
    Some((
        Composer {
            empty,
            placeholder,
            working,
            limit_notice,
        },
        status,
    ))
}

/// A numbered or pointed row of the limit menu, with the label a wrapped row adds to.
struct LimitChoice {
    selected: bool,
    column: usize,
    label: String,
}

/// A row of a menu: an optional pointer, an optional number of one or two digits, a label.
fn limit_choice(line: &str) -> Option<(LimitChoice, Option<usize>)> {
    let mut column = line.chars().take_while(|c| *c == ' ').count();
    let mut body = line.trim();
    let mut selected = false;
    if let Some(rest) = body.strip_prefix(POINTERS) {
        body = rest
            .strip_prefix(' ')
            .filter(|label| !label.starts_with(' '))?;
        selected = true;
        column += 2;
    }
    let (number, label) = match body.split_once(". ") {
        Some((digits, label))
            if (1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (digits.parse().ok(), label.trim_start())
        }
        _ => (None, body),
    };
    (!label.is_empty()).then(|| {
        (
            LimitChoice {
                selected,
                column,
                label: label.to_string(),
            },
            number,
        )
    })
}

/// The first wait choice identifies Claude's limit menu even on plans without
/// automatic continuation. Only read the final numbered menu and its key hints.
pub(crate) fn model_limit_menu(lines: &[String]) -> bool {
    model_limit_parts(lines).is_some()
}

/// Where the pointer is in Claude's limit menu, and where its choice to wait here is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitMenu {
    /// The choice the pointer is on, counted from zero.
    pub selected: usize,
    /// The choice to wait here and continue on its own at the reset, counted from zero.
    pub wait: usize,
}

impl LimitMenu {
    /// The key that brings the pointer one row closer to the choice to wait here, or
    /// Enter once it is on it. Never a key that picks another choice.
    #[must_use]
    pub fn step_to_wait(&self) -> crate::FolderStep {
        use std::cmp::Ordering;
        match self.selected.cmp(&self.wait) {
            Ordering::Equal => crate::FolderStep::Confirm,
            Ordering::Less => crate::FolderStep::MoveDown,
            Ordering::Greater => crate::FolderStep::MoveUp,
        }
    }
}

/// Only a unique automatic wait choice gives Vapor a target for the keyboard.
pub(crate) fn limit_menu(lines: &[String]) -> Option<LimitMenu> {
    model_limit_parts(lines)?.1
}

/// The model a limit stopped, as Claude's model-limit menu names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitedModel {
    /// The refusal names the model, as in `You've hit your Fable limit`.
    Named(String),
    /// Older clients say `You've hit your limit for this model.` and name none.
    Unnamed,
}

/// Rows above the choices that the menu's heading is read from: a narrow window wraps it.
const HEADING_ROWS: usize = 3;

/// Longest model name read from a heading. Claude Code names a family (`Fable`, `Opus`).
const MODEL_NAME_CHARS: usize = 24;

/// The refusal can be inline above an idle editor or in a menu heading.
/// Claude Code 2.1.357 leaves it above the menu rule, sometimes many blank
/// rows away. Only the last notice there can name the model.
pub(crate) fn limited_model(lines: &[String]) -> Option<LimitedModel> {
    let (rows, inline) = if let Some((heading, _)) = model_limit_parts(lines) {
        let last = heading.last()?;
        if eq_norm_words(last, "What do you want to do?") {
            let question = lines.iter().rposition(|row| row == last)?;
            let (rule, above) = lines[..question].split_last()?;
            let rule = rule.trim_end();
            if !is_frame_rule(rule, '▔') && !is_frame_rule(rule, '─') {
                return None;
            }
            // The classic renderer shows the command that opened the menu under the refusal.
            let above = match above.iter().rposition(|row| !is_blank(row)) {
                Some(at) if eq_norm_words(&above[at], "❯ /rate-limit-options") => &above[..at],
                _ => above,
            };
            (last_inline_limit(above, above.len())?, true)
        } else {
            let heading = &heading[heading.len().saturating_sub(HEADING_ROWS)..];
            let rows = heading
                .rsplit(|row| {
                    is_frame_rule(row.trim_end(), '─') || is_frame_rule(row.trim_end(), '▔')
                })
                .next()?;
            (rows, false)
        }
    } else {
        let editor = composer(lines)?;
        if editor.limit_notice != Some(ClaudeLimitNotice::Refusal)
            || editor.working
            || !editor.empty
        {
            return None;
        }
        let (top, _, _) = composer_bounds(lines)?;
        (inline_limit_notice(&lines[..top])?, true)
    };
    let text = rows
        .iter()
        .map(|row| row.trim())
        .collect::<Vec<_>>()
        .join(" ");
    // In older menus the heading itself must begin with the refusal. A quote
    // inside an answer or a command can contain the same words.
    let body = if inline {
        text.strip_prefix('⎿')?
    } else {
        notice_body(&text)
    };
    let rest = strip_prefix_norm_words(body, "You've hit your")?.trim_start();
    if strip_prefix_norm_words(rest, "limit for this model").is_some() {
        return Some(LimitedModel::Unnamed);
    }
    let name = split_once_ci(rest, " limit")?.0;
    (name.chars().count() <= MODEL_NAME_CHARS
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-')))
    .then(|| LimitedModel::Named(name.to_string()))
}

/// Whether `footer` is Claude Code's key-hint block at the bottom of its limit menu.
///
/// Allocation-free so every non-limit screen rejects immediately. Accepts case, separator
/// (`·`, `•`, `|`), narrow-terminal wrapping, and extra key-hint clauses (such as navigation
/// or tab shortcuts), while rejecting prose or incomplete hints.
fn is_limit_menu_hint(footer: &[String]) -> bool {
    if !(1..=3).contains(&footer.len()) {
        return false;
    }
    if eq_norm_hint_rows(footer, "Enter to confirm · Esc to cancel")
        || eq_norm_hint_rows(footer, "Enter to select · Esc to cancel")
    {
        return true;
    }
    if footer.len() != 1 {
        return false;
    }
    let mut count = 0usize;
    let mut has_confirm = false;
    let mut has_cancel = false;
    for clause in hint_clauses(footer[0].trim()) {
        count += 1;
        if count > 4 || clause.chars().count() > 48 || !names_a_key(clause) {
            return false;
        }
        if eq_norm_words(clause, "enter to confirm")
            || eq_norm_words(clause, "enter to select")
            || eq_norm_words(clause, "enter confirm")
            || eq_norm_words(clause, "enter select")
        {
            has_confirm = true;
        } else if eq_norm_words(clause, "esc to cancel")
            || eq_norm_words(clause, "escape to cancel")
            || eq_norm_words(clause, "esc cancel")
        {
            has_cancel = true;
        }
    }
    (2..=4).contains(&count) && has_confirm && has_cancel
}

/// The heading above Claude's limit choices and, when available, the way to wait here.
fn model_limit_parts(lines: &[String]) -> Option<(&[String], Option<LimitMenu>)> {
    const STOP: [&str; 2] = [
        "Stop and wait for limit to reset",
        "Wait for limit to reset",
    ];
    let lines = above_title_rule(lines);
    let last = lines.iter().rposition(|l| !is_blank(l))?;
    // Only the footer and its adjacent choices matter. A small window can wrap each label
    // across several physical rows or clip the refusal above.
    let tail = &lines[last.saturating_sub(23)..=last];
    let mut blocks = tail.rsplit(|l| is_blank(l)).filter(|b| !b.is_empty());
    let footer = blocks.next()?;
    if !is_limit_menu_hint(footer) {
        return None;
    }
    let block = blocks.next()?;
    let mut choices: Vec<LimitChoice> = Vec::with_capacity(block.len());
    for line in block {
        let (row, number) = limit_choice(line)?;
        if let Some(number) = number {
            if number != choices.len() + 1 {
                return None;
            }
            choices.push(row);
        } else {
            let previous = choices.last_mut()?;
            if row.selected {
                return None;
            }
            if line.starts_with(char::is_whitespace) {
                previous.label.push(' ');
            }
            previous.label.push_str(&row.label);
        }
    }
    let [first, _, ..] = choices.as_slice() else {
        return None;
    };
    let selected = choices.iter().position(|choice| choice.selected)?;
    if !STOP
        .iter()
        .any(|label| eq_norm_compact_rows(&[first.label.as_str()], label))
        || choices.iter().any(|choice| choice.column != first.column)
        || choices.iter().filter(|choice| choice.selected).count() != 1
    {
        return None;
    }
    let mut waits = choices
        .iter()
        .enumerate()
        .filter(|(_, choice)| waits_here(&choice.label));
    let menu = match (waits.next(), waits.next()) {
        (Some((wait, _)), None) => Some(LimitMenu { selected, wait }),
        _ => None,
    };
    Some((blocks.next().unwrap_or(&[]), menu))
}

/// Claude's choice to wait at the limit and continue on its own, in each of the client's
/// wordings: at a time it names, shortly, or when the limit resets.
fn waits_here(label: &str) -> bool {
    const WAIT: &str = "Wait here, then continue automatically";
    const WHEN: [&str; 3] = [
        "shortly",
        "when the limit resets",
        "when your usage limit resets",
    ];
    let Some(rest) = strip_prefix_norm_words(label, WAIT) else {
        return false;
    };
    let rest = rest.trim();
    WHEN.iter().any(|when| eq_norm_words(rest, when))
        || strip_prefix_norm_words(rest, "at").is_some_and(|time| !time.trim().is_empty())
}

/// Rows of the screen's tail the older limit menu is looked for in.
const LEGACY_TAIL_ROWS: usize = 14;

/// A row under a menu that tells which keys answer it.
fn is_menu_hint(line: &str) -> bool {
    [
        "enter to confirm",
        "esc to cancel",
        "escape to cancel",
        "press enter to select",
        "press enter to confirm",
    ]
    .iter()
    .any(|hint| crate::rows::starts_with_ci(line, hint))
}

/// Older Claude Code asks what to do at a usage limit with numbered stop and payment choices
/// at the foot of the screen. The menu is the last thing drawn: under it there is at most
/// its key hint, and the composer replaces it when it closes. The choices are numbered from
/// one, the first stops and waits, and the others are the client's own payment offers.
pub(crate) fn legacy_limit_menu(lines: &[String]) -> bool {
    let mut tail: [&str; LEGACY_TAIL_ROWS] = [""; LEGACY_TAIL_ROWS];
    let mut count = 0;
    for line in above_title_rule(lines).iter().rev() {
        let row = strip_box_frame(line);
        if row.is_empty() || is_decorative(row) {
            continue;
        }
        tail[count] = row;
        count += 1;
        if count == LEGACY_TAIL_ROWS {
            break;
        }
    }
    // `tail` runs from the screen's last row upward.
    let tail = &tail[..count];
    let Some(end) = tail.iter().position(|row| !is_menu_hint(row)) else {
        return false;
    };
    let choices = tail[end..]
        .iter()
        .take_while(|row| menu_option(row).is_some())
        .count();
    if !(2..=3).contains(&choices) {
        return false;
    }
    // Bottom up: the last choice first.
    tail[end..end + choices]
        .iter()
        .rev()
        .enumerate()
        .all(|(index, row)| {
            let Some(option) = menu_option(row) else {
                return false;
            };
            option.digit == Some(index + 1)
                && if index == 0 {
                    ["stop and wait", "stop and wait for limit to reset"]
                        .iter()
                        .any(|label| eq_norm_words(option.label, label))
                } else {
                    [
                        "switch to usage credits",
                        "switch to usage credits (pay-as-you-go)",
                        "buy extra usage",
                        "upgrade plan",
                        "upgrade your plan",
                    ]
                    .iter()
                    .any(|label| eq_norm_words(option.label, label))
                }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────────────────────────";
    const TRUST_ROW: &str = " Quick safety check: Is this a project you created or one you trust?";
    const HINT: &str = " Enter to confirm · Esc to cancel";

    fn screen(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    /// The client's question about /work/app in its frame, with `choices` under it.
    fn question(choices: &[&str]) -> Vec<String> {
        let mut rows = vec![
            RULE,
            " Accessing workspace:",
            "",
            " /work/app",
            "",
            TRUST_ROW,
            "",
        ];
        rows.extend_from_slice(choices);
        rows.extend_from_slice(&["", HINT, "", ""]);
        screen(&rows)
    }

    fn accept_row(prefix: &str) -> String {
        format!("{prefix}{ACCEPT_LABEL}")
    }

    /// The reading where the terminal's width is not known: (folder, selected, accept).
    fn read(rows: &[String]) -> Option<(String, usize, usize)> {
        folder_question(rows, None).map(|q| {
            assert_eq!(q.repository, None);
            (q.folder.unwrap_or_default(), q.selected, q.accept)
        })
    }

    fn row_with(rows: &[String], text: &str) -> usize {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("no row has {text}"))
    }

    fn accepting(label: &str) -> bool {
        choice_words(label).is_some_and(|words| accepts(&words) == Some(Covers::Folder))
    }

    fn declining(label: &str) -> bool {
        choice_words(label).is_some_and(|words| declines(&words))
    }

    #[test]
    fn the_question_is_read_from_the_last_block_on_the_screen() {
        let found = read(&question(&[" ❯ No, exit", &accept_row("   ")])).unwrap();
        assert_eq!(found, ("/work/app".to_string(), 0, 1));

        let moved = read(&question(&["   No, exit", &accept_row(" ❯ ")])).unwrap();
        assert_eq!((moved.1, moved.2), (1, 1));

        // Older clients put the accepting choice first and number both.
        let numbered = read(&question(&[&accept_row(" ❯ 1. "), "   2. No, exit"])).unwrap();
        assert_eq!((numbered.1, numbered.2), (0, 0));

        // The hint is optional, and blank rows can sit above it.
        let mut bare = question(&[" ❯ No, exit", &accept_row("   ")]);
        bare.truncate(row_with(&bare, "Esc to cancel") - 1);
        assert!(read(&bare).is_some());
        let mut spaced = question(&[" ❯ No, exit", &accept_row("   ")]);
        let hint = row_with(&spaced, "Esc to cancel");
        spaced.insert(hint, String::new());
        assert!(read(&spaced).is_some());
        // The choices need no blank row above them.
        let mut tight = question(&[" ❯ No, exit", &accept_row("   ")]);
        tight.remove(row_with(&tight, "No, exit") - 1);
        assert!(read(&tight).is_some());
    }

    #[test]
    fn a_choice_is_read_by_what_it_grants() {
        for label in [
            "No",
            "No, exit",
            "No, exit Claude Code",
            "no, EXIT",
            "No, quit",
            "No, exit Claude",
            "No. Quit Claude Code.",
        ] {
            assert!(declining(label), "{label}");
        }
        for label in [
            "No, don't exit",
            "No, continue without these permissions",
            "Exit",
            "Not now, exit",
            "No, exit the client",
            "No,exit",
            "No, exit 2",
        ] {
            assert!(!declining(label), "{label}");
        }
        for label in [
            ACCEPT_LABEL,
            "Yes, trust this folder",
            "Yes, proceed",
            "Yes, continue",
            "YES, TRUST IT",
            "Yes, I trust this directory",
            "Yes, I trust the workspace",
            "Yes, trust this project",
            "Yes, I trust this folder.",
        ] {
            assert!(accepting(label), "{label}");
        }
        for label in [
            "Yes",
            "Yes, I accept",
            "Trust and continue",
            "Sure, trust it",
            "Yes, I trust this folder and every subfolder",
            "Yes, trust this folder and bypass permissions",
            "Yes, trust and skip permission prompts",
            "Yes, trust this folder and run its hooks without asking",
            "Yes, trust and turn on auto mode",
            "Yes, proceed without permission checks",
            "Yes, trust these folders",
            "Yes, trust this whole drive",
            "Yes, trust this computer",
            "Yes, trust /",
            "Yes, trust the folders above it",
            "Yes, trust for good",
            "Yes, I trust these settings",
            "Yes, don't trust this folder",
            "Yes, trust it always",
            "Yes,I trust this folder",
            "Yes, I trust this folder for 30 days",
            // Letters that only look like ASCII ones, fullwidth forms, format characters and
            // a no-break space.
            "Yes, I trust this folder and \u{435}very subfolder",
            "Yes, I trust this f\u{43e}lder",
            "Yes, I trust \u{ff41}\u{ff4c}\u{ff4c} folders",
            "Yes, I trust this folder and a\u{200c}ll subfolders",
            "Yes, I tr\u{2060}ust this folder",
            "Yes, I trust this\u{a0}folder",
        ] {
            assert!(!accepting(label), "{label}");
            assert!(!declining(label), "{label}");
        }
    }

    #[test]
    fn at_most_one_row_under_the_choices_and_it_names_a_key() {
        let mut rows = question(&[" ❯ No, exit", &accept_row("   ")]);
        let hint = row_with(&rows, "Esc to cancel");
        for named in [
            " ↑/↓ to choose · Enter to answer",
            " Esc to cancel",
            " Press Tab to switch",
            " Return to confirm",
            " ESCAPE to leave",
        ] {
            rows[hint] = named.into();
            assert!(read(&rows).is_some(), "{named}");
        }
        for other in [
            " This also trusts every folder on this computer.",
            " Press Ctrl-C again to exit",
            " Entering this folder trusts it",
            " 3. Cancel",
        ] {
            rows[hint] = other.into();
            assert_eq!(read(&rows), None, "{other}");
        }
        rows[hint] = " ↑/↓ to choose".into();
        rows[hint + 1] = " Enter to answer".into();
        assert_eq!(read(&rows), None, "two rows of text");
    }

    #[test]
    fn the_dialog_starts_at_its_rule_with_nothing_drawn_between() {
        let live = question(&[" ❯ No, exit", &accept_row("   ")]);
        // A short terminal scrolled the rule away.
        assert_eq!(read(&live[1..]), None);
        let first = row_with(&live, "No, exit");
        for between in [
            "────────────────── Settings ──────────────────",
            "   ────────────────────",
            "╭──────────────────────────────╮",
            " ❯ 1. Yes",
            " Press ❯ to go on",
        ] {
            let mut rows = live.clone();
            rows.insert(first - 1, between.into());
            assert_eq!(read(&rows), None, "{between}");
        }
        // Another dialog drawn under a trust frame that was never cleared.
        let mut managed = live.clone();
        managed.splice(
            first - 1..first + 2,
            screen(&[
                "",
                " Managed settings require approval",
                "",
                " ❯ No, exit Claude Code",
                "   Yes, I trust these settings",
            ]),
        );
        assert_eq!(read(&managed), None);
        // The rule is looked for this far up and no further.
        let mut warned = live.clone();
        warned.splice(
            6..6,
            std::iter::repeat_n(" ⚠ A warning".to_string(), RULE_REACH - 7),
        );
        assert!(read(&warned).is_some());
        warned.insert(6, " ⚠ A warning".into());
        assert_eq!(read(&warned), None);
    }

    #[test]
    fn the_title_can_say_anything_and_the_folder_is_never_guessed() {
        let reworded = screen(&[
            RULE,
            " Trust this workspace?",
            "",
            " /work/app",
            "",
            " Before you start: do you know who wrote the code here?",
            " ⚠ Its settings run hooks without asking.",
            "",
            " ❯ No, exit Claude Code",
            "   Yes, trust this folder",
            "",
            " ↑/↓ to choose · Enter to answer",
        ]);
        assert_eq!(read(&reworded), Some(("/work/app".to_string(), 0, 1)));

        // A title that wraps stays title.
        let wrapped = screen(&[
            RULE,
            " Do you trust the files in this",
            " folder?",
            "",
            " /work/app",
            "",
            " ❯ 1. Yes, proceed",
            "   2. No, exit",
            "",
            HINT,
        ]);
        assert_eq!(read(&wrapped), Some(("/work/app".to_string(), 0, 0)));

        // The question asks about trust, and the folder's own name does not count.
        let mut untrusted = question(&[" ❯ No, exit", &accept_row("   ")]);
        let body = row_with(&untrusted, "Quick safety check");
        untrusted[body] = " Quick safety check: Is this a project you created?".into();
        assert_eq!(read(&untrusted), None);
        let folder = row_with(&untrusted, "/work/app");
        untrusted[folder] = " /work/trusted".into();
        assert_eq!(read(&untrusted), None);
        untrusted[body] = " Trusting this folder loads its settings.".into();
        assert!(read(&untrusted).is_some());
        untrusted[body] = " Untrusted code can run here.".into();
        assert_eq!(read(&untrusted), None);

        // The title is the row under the rule. A folder never takes its place, and a
        // question that shows no folder is not read.
        let live = question(&[" ❯ No, exit", &accept_row("   ")]);
        let mut untitled = live.clone();
        untitled.drain(1..3);
        assert_eq!(read(&untitled), None);
        let mut blank_title = live.clone();
        blank_title.remove(1);
        assert_eq!(read(&blank_title), None);
        let mut folderless = live.clone();
        folderless.remove(row_with(&folderless, "/work/app"));
        assert_eq!(read(&folderless), None);

        // A wrapped name is read whole.
        let mut long = live.clone();
        let prefix = format!("/work/{}a long na", "a".repeat(43));
        long[folder] = format!(" {prefix}");
        long.insert(folder + 1, " me/app".into());
        assert_eq!(read(&long).unwrap().0, format!("{prefix}me/app"));
        // A home folder is the name the client shows. A shortened one is never read.
        let mut home = live.clone();
        home[folder] = " ~/work/app".into();
        assert_eq!(read(&home).unwrap().0, "~/work/app");
        home[folder] = " /work/…/app".into();
        assert_eq!(read(&home), None);

        // A compact layout has no blank rows. A row with room for the next row's first word
        // ended its paragraph, so the question is not read as part of the folder.
        let compact = screen(&[
            RULE,
            " Trust this workspace?",
            " /work/app",
            " Do you trust the code here?",
            "",
            " ❯ No, exit",
            &accept_row("   "),
        ]);
        assert_eq!(read(&compact).unwrap().0, "/work/app");
        // A name the client broke at the frame's width, inside a word or at a space, goes on.
        let long = format!("/work/{}", "a".repeat(52));
        let spaced = format!("/work/{} {}/app", "a".repeat(40), "b".repeat(15));
        for (rows, folder) in [
            ([format!(" {long}"), " /app".into()], format!("{long}/app")),
            (
                [
                    format!(" /work/{}", "a".repeat(40)),
                    format!(" {}/app", "b".repeat(15)),
                ],
                spaced,
            ),
        ] {
            let wrapped = screen(&[
                RULE,
                " Trust this workspace?",
                &rows[0],
                &rows[1],
                " Do you trust the code here?",
                "",
                " ❯ No, exit",
                &accept_row("   "),
            ]);
            assert_eq!(read(&wrapped).unwrap().0, folder, "{folder}");
        }
    }

    #[test]
    fn a_choice_or_hint_at_the_terminals_edge_may_have_been_cut_off() {
        let mut rows = question(&[" ❯ No, exit", &accept_row("   ")]);
        let hint = row_with(&rows, "Esc to cancel");
        rows[hint] = " Enter to confirm".into();
        // The accepting choice is 27 columns wide.
        assert!(folder_question(&rows, Some(28)).is_some());
        assert!(folder_question(&rows, Some(27)).is_none());
        // Blank cells at the edge are not text.
        rows[hint] = format!(" Enter to confirm{}", " ".repeat(11));
        assert!(folder_question(&rows, Some(28)).is_some());
        rows[hint] = " Enter to confirm · Esc to c".into();
        assert!(folder_question(&rows, Some(28)).is_none());
        // Nothing is known about the edge without the width.
        assert!(read(&rows).is_some());
    }

    #[test]
    fn an_accepting_choice_that_may_still_be_drawn_needs_the_clients_own_label() {
        // Nothing under the choices: the last row can stop short of a wider grant.
        let mut rows = question(&[" ❯ No, exit", "   Yes, trust this folder"]);
        assert!(read(&rows).is_some());
        let hint = row_with(&rows, "Esc to cancel");
        rows.truncate(hint - 1);
        assert_eq!(read(&rows), None);
        for drawn in ["Yes, I trust", "Yes, I trust this fold"] {
            rows[hint - 2] = format!("   {drawn}");
            assert_eq!(read(&rows), None, "{drawn}");
        }
        rows[hint - 2] = accept_row("   ");
        assert!(read(&rows).is_some());
        // An accepting choice above the last row is drawn in full.
        let first = question(&[" ❯ 1. Yes, proceed", "   2. No, exit"]);
        assert!(read(&first[..first.len() - 4]).is_some());
    }

    #[test]
    fn text_below_the_choices_means_nobody_is_being_asked() {
        let live = question(&[" ❯ No, exit", &accept_row("   ")]);
        // The client leaves the dead question on screen after Esc and prints why it quit.
        let mut exited = live.clone();
        exited.truncate(exited.len() - 2);
        exited.push(String::new());
        exited.push("Claude Code didn't start because this folder was declined.".into());
        exited.push("Run claude again and choose Yes, or run it in another folder.".into());
        assert_eq!(read(&exited), None);

        let mut with_prompt = live.clone();
        with_prompt.truncate(with_prompt.len() - 2);
        with_prompt.push("me@host app %".into());
        assert_eq!(read(&with_prompt), None);

        let mut quoted = live.clone();
        quoted.truncate(quoted.len() - 2);
        quoted.extend(screen(&["", RULE, "❯ ", RULE, "  ⏵⏵ auto mode on"]));
        assert_eq!(read(&quoted), None);
        assert!(composer(&quoted).is_some());
    }

    #[test]
    fn rows_that_only_resemble_the_choices_are_not_a_question() {
        let accept = accept_row("   ");
        for choices in [
            vec!["   No, exit", accept.as_str()],
            vec![" ❯ No, exit", &accept_row(" ❯ ")],
            vec![" ❯ No, exit", &accept_row("     ")],
            vec![" ❯ Maybe later", accept.as_str()],
            vec![" ❯ No, exit", &format!("{accept} and every subfolder")],
            vec![" ❯ No, exit", &accept_row("   Sure. ")],
            vec![" ❯ 1. No, exit", accept.as_str()],
            vec![" ❯ 2. No, exit", &accept_row("   1. ")],
            vec![" ❯ No, exit"],
            vec![" ❯  No, exit", accept.as_str()],
            vec![" › No, exit", accept.as_str()],
            vec![" > No, exit", accept.as_str()],
        ] {
            assert_eq!(read(&question(&choices)), None, "{choices:?}");
        }
        assert_eq!(read(&[]), None);
        assert_eq!(read(&screen(&["", ""])), None);
        // Exactly two choices: a third one is never left for the pointer to land on.
        let third = question(&[" ❯ No, exit", &accept, "   Yes, for this session only"]);
        assert_eq!(read(&third), None);
        let middle = question(&["   No, exit", &accept_row(" ❯ "), "   No, quit"]);
        assert_eq!(read(&middle), None);
        // The client's variant that continues without the folder's permissions does not exit.
        let backstop = question(&[" ❯ No, continue without these permissions", &accept]);
        assert_eq!(read(&backstop), None);
    }

    fn composed(above: &[&str], draft: &[&str], status: &[&str]) -> Vec<String> {
        let mut rows = above.to_vec();
        rows.push(RULE);
        rows.extend_from_slice(draft);
        rows.push(RULE);
        rows.extend_from_slice(status);
        rows.extend_from_slice(&["", ""]);
        screen(&rows)
    }

    const STATUS: [&str; 5] = [
        "  week 12% (resets Mon 23:00)",
        "  ⏵⏵ auto mode on (shift+tab to cycle)",
        "",
        "  ⏺ main",
        "  ◯ general-purpose  Build the work queue   13m 20s · ↓ 217.2k tokens",
    ];

    const IDLE: Composer = Composer {
        empty: true,
        placeholder: None,
        working: false,
        limit_notice: None,
    };

    #[test]
    fn the_composer_is_found_under_any_status_rows() {
        let idle = ["⏺ Done.", "", "✻ Cooked for 1m 6s", ""];
        assert_eq!(composer(&composed(&idle, &["❯ "], &STATUS)), Some(IDLE));
        // The client's own separator is a no-break space. Older clients drew a plain one.
        for bare in ["❯\u{a0}", "❯", ">"] {
            assert_eq!(
                composer(&composed(&idle, &[bare], &[])),
                Some(IDLE),
                "{bare:?}"
            );
        }
        // The client's own placeholders stand in for an empty draft, where the insertion
        // point is on their first letter. The rows say where that is.
        for (placeholder, column) in [
            ("❯\u{a0}Try \"fix lint errors\"", 2),
            ("❯ Try \"how does main.rs work?\"", 2),
            ("❯\u{a0}Send a message to try again", 2),
            ("❯\u{a0}Once fixed, send a message", 2),
            ("❯\u{a0}Run /rewind to go back", 2),
            ("❯ Resend your message to try again", 2),
            (" ❯ Try \"fix lint errors\"", 3),
        ] {
            assert_eq!(
                composer(&composed(&idle, &[placeholder], &STATUS)),
                Some(Composer {
                    empty: false,
                    placeholder: Some((idle.len() + 1, column)),
                    ..IDLE
                }),
                "{placeholder:?}"
            );
        }
        for draft in [
            &["❯ fix the build"][..],
            &["❯\u{a0}fix the build"],
            &["❯ first line", "  second line"],
            &["❯ Press up to edit queued messages"],
            &["❯ Try \"a\" and \"b\""],
            &["❯ Try this"],
            &["❯ Send a message to try again tomorrow"],
            &["❯ Once fixed, send a message to the group"],
            &["❯ /rewind"],
            &["! ls -la"],
            &["# remember this"],
        ] {
            assert_eq!(
                composer(&composed(&idle, draft, &STATUS)),
                Some(Composer {
                    empty: false,
                    ..IDLE
                }),
                "{draft:?}"
            );
        }
        let named = "──────────────────────────────────────── release notes ──";
        let mut rows = composed(&idle, &["❯ "], &STATUS);
        let top = rows.iter().position(|l| l == RULE).unwrap();
        rows[top] = named.into();
        assert!(composer(&rows).is_some_and(|c| c.empty));
    }

    #[test]
    fn a_reviewer_title_is_not_the_main_turn_status() {
        for (hint, expected) in [("  ? for shortcuts", false), ("  esc to interrupt", true)] {
            let status = [hint, "", "  ⏺ main", "  ◯ reviewer  Check esc to interrupt"];
            let rows = composed(&["⏺ Done."], &["❯ Vapor: Check result"], &status);
            assert_eq!(composer(&rows).unwrap().working, expected);
        }
    }

    #[test]
    fn a_turn_in_progress_shows_above_the_composer_or_in_its_status() {
        let working = |above: &[&str], draft: &[&str], status: &[&str]| {
            composer(&composed(above, draft, status)).map(|c| c.working)
        };
        let spinning = [
            "⏺ Reading the file.",
            "",
            "· Generating… (42m 29s · ↓ 24.0k tokens)",
            "  ⎿  Tip: Use /btw to ask a quick side question",
            "",
        ];
        assert_eq!(working(&spinning, &["❯ "], &STATUS), Some(true));
        let tasks = [
            "✶ Fixing bug #12 in the parser… (3s)",
            "  ⎿  ☐ Reproduce",
            "     ☐ Fix",
            "",
        ];
        assert_eq!(working(&tasks, &["❯ next"], &STATUS), Some(true));
        assert_eq!(working(&["✻ Pondering…", ""], &["❯ "], &[]), Some(true));
        // A message sent during the turn waits under the progress row.
        let queued = ["· Generating… (4s)", "", "❯ stop", ""];
        assert_eq!(working(&queued, &["❯ "], &STATUS), Some(true));
        let interruptible = ["  ⏵⏵ auto mode on · esc to interrupt"];
        assert_eq!(working(&["⏺ Hi"], &["❯ "], &interruptible), Some(true));

        for settled in [
            &["⏺ Done.", "", "✻ Cooked for 1m 6s", ""][..],
            &["⏺ Done.", "", "✻ Cooked for 42m", ""],
            &[
                "⏺ The spinner said Generating… (really)",
                "  and stopped.",
                "",
            ],
            &["⏺ Waiting…", ""],
            &["✻ Conversation compacted (ctrl+o for history)", ""],
            &["· Generating…and more", ""],
        ] {
            assert_eq!(
                working(settled, &["❯ "], &STATUS),
                Some(false),
                "{settled:?}"
            );
        }
        assert_eq!(composer(&screen(&["$ ls", "a b c", "$"])), None);
    }

    #[test]
    fn a_screen_that_takes_an_answer_is_not_a_composer() {
        let idle = ["⏺ Done.", ""];
        // A menu or a key hint below the second rule has the keyboard.
        for status in [
            &[
                "   4. Chat about this",
                "",
                " Enter to select · Esc to cancel",
            ][..],
            &[" ❯ 1. Yes", "   2. No"],
            &[" > Resume this session"],
            &[" Continue? [y/n]"],
        ] {
            assert_eq!(
                composer(&composed(&idle, &["❯ "], status)),
                None,
                "{status:?}"
            );
        }
        // One rule opens a dialog. It does not make a composer.
        let dialog = screen(&[
            RULE,
            " Bash command",
            "",
            "   make test",
            "",
            " ❯ 1. Yes",
            "   2. No",
        ]);
        assert_eq!(composer(&dialog), None);
        assert_eq!(
            composer(&question(&[" ❯ No, exit", &accept_row("   ")])),
            None
        );
        // The row under the first rule must be the prompt.
        assert_eq!(
            composer(&composed(&idle, &["  quoted text"], &STATUS)),
            None
        );
        assert_eq!(composer(&composed(&idle, &["❯draft"], &STATUS)), None);
        assert_eq!(composer(&composed(&idle, &["❯ one", "two"], &STATUS)), None);
        assert_eq!(composer(&composed(&idle, &[], &STATUS)), None);
        // A rule in a reply is indented with the reply.
        let reply = screen(&[
            "⏺ Before",
            "  ────────────────────",
            "  after",
            "  ────────────────────",
            "  end",
        ]);
        assert_eq!(composer(&reply), None);
    }

    #[test]
    fn the_limit_notice_is_read_only_on_the_first_row_under_the_composer() {
        const NOTICE: &str = "  ⚠ Usage limit reached · limit resets 10pm";
        const WAITING: &str =
            "    Continuing automatically at 10pm · Esc to cancel · /usage-credits to continue now";
        let noticed = |status: &[&str]| {
            composer(&composed(&["⏺ Done."], &["❯ "], status)).map(|c| c.limit_notice.is_some())
        };
        assert_eq!(noticed(&[NOTICE, WAITING]), Some(true));
        assert_eq!(noticed(&[NOTICE]), Some(true));
        assert_eq!(noticed(&["  Usage limit reached"]), Some(true));
        for notice in [
            "Usage limit reached · set to continue automatically at 10pm",
            "Usage limit reached again · set to continue automatically at 10pm",
        ] {
            assert_eq!(noticed(&[notice]), Some(true));
        }
        // The waiting row can wrap once.
        assert_eq!(
            noticed(&[
                NOTICE,
                "    Continuing automatically at 10pm ·",
                "    Esc to cancel · /usage-credits to continue now",
            ]),
            Some(true)
        );
        // A notice that says more does not stop the session.
        for other in [
            "  ⚠ Usage limit reached · limit resets 10pm · wrapping up",
            "  ⚠ Usage limit reached soon",
            "  ⚠ Usage limit reached · limit resets ",
            "  Usage limit reached again · set to continue automatically at",
            "  Usage limit reached · wrapping up",
            "  Fable limit reached · continuing on Opus",
            "  Approaching usage limit · resets 10pm",
        ] {
            assert_eq!(noticed(&[other]), Some(false), "{other}");
            assert!(!using_credits(other, None));
        }
        // Lower down it is some other status row.
        assert_eq!(noticed(&["  ⏵⏵ auto mode on", NOTICE]), Some(false));
        // A question under the notice takes the keyboard.
        assert_eq!(
            noticed(&[NOTICE, "    Enter to confirm · Esc to cancel"]),
            None
        );
        assert_eq!(noticed(&[NOTICE, WAITING, " ❯ 1. Continue now"]), None);
        // Above the composer the same words are conversation.
        let quoted = composed(&[NOTICE, WAITING], &["❯ "], &STATUS);
        assert_eq!(composer(&quoted), Some(IDLE));
    }

    #[test]
    fn an_offer_or_an_incomplete_notice_does_not_mean_paid_use() {
        for row in [
            "Switch to usage credits",
            "Add funds to continue with usage credits",
            "Now using usage credits?",
            "Now using credits?",
            "Now using credits · press Enter to confirm",
            "You're now using usage credits · Your 5-hour limit resets",
            "Now using usage credits · Your weekly limit resets 2pm · press Enter",
            "Usage limit reached · brief included wrap-up, then usage credits?",
            "Usage limit reached · brief included wrap-up, then usage credits · press Enter",
        ] {
            assert!(!using_credits(row, None), "{row}");
        }
    }

    #[test]
    fn some_inline_refusals_have_no_reset_time() {
        for body in [
            "You've hit your limit",
            "You've hit your usage limit",
            "You've hit your session limit",
            "You've hit your channel's monthly spend limit.",
            "You've hit your monthly spend limit · /usage-credits to raise it",
            "You're out of usage credits · /usage-credits to buy more",
            "You're out of usage credits. Switch to another model",
            "You're out of usage credits. /model to switch models.",
            "You're out of extra usage",
            "Your organization is out of usage credits. Contact your admin to add more.",
            "Your organization is out of usage credits for Claude Code · Ask your billing team to add credits",
            "Your organization is out of usage credits for Claude Code · Add credits",
        ] {
            let inline = format!("  ⎿  {body}");
            assert!(inline_limit_notice(&screen(&[&inline])).is_some(), "{body}");
        }
        assert!(
            inline_limit_notice(&screen(&[
                "  ⎿  You’re out of usage credits ·",
                "     /usage-credits to buy more",
            ]))
            .is_some()
        );
        for body in [
            "You've hit your fast limit",
            "You've hit your limit soon",
            "You're out of usage credits?",
        ] {
            assert!(!matches_inline_limit_words(body, &[]), "{body}");
        }
    }

    #[test]
    fn the_model_limit_menu_is_the_last_block_on_the_screen() {
        let menu = [
            "  You've hit your limit for this model.",
            "",
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at 10pm",
            "   3. Switch to usage credits",
            "",
            " Enter to confirm · Esc to cancel",
        ];
        assert!(model_limit_menu(&screen(&menu)));
        // The pointer can be on any choice, and a narrow terminal wraps a label.
        let mut moved = menu;
        moved[2] = "   1. Stop and wait for limit to reset";
        moved[3] = " ❯ 2. Wait here, then continue automatically at 10pm";
        assert!(model_limit_menu(&screen(&moved)));
        let wrapped = [
            " ❯ 1. Stop and wait for limit to",
            "      reset",
            "   2. Wait here, then continue",
            "      automatically at 10pm",
            "   3. Upgrade your plan",
            "",
            " Enter to confirm · Esc to",
            " cancel",
        ];
        assert!(model_limit_menu(&screen(&wrapped)));

        for (row, text) in [
            (2, "   1. Stop and wait for limit to reset"),
            (2, " ❯ 1. Stop"),
            (3, " ❯ 2. Wait here, then continue automatically at 10pm"),
            (4, "   4. Switch to usage credits"),
            (6, " Press any key"),
        ] {
            let mut rows = menu;
            rows[row] = text;
            assert!(!model_limit_menu(&screen(&rows)), "{text}");
        }
        // Quoted above a composer, the menu is not the last block.
        let mut quoted = menu.to_vec();
        quoted.extend_from_slice(&["", RULE, "❯ ", RULE]);
        assert!(!model_limit_menu(&screen(&quoted)));
        assert!(!model_limit_menu(&[]));
    }

    #[test]
    fn every_wording_of_the_wait_choice_is_the_limit_menu() {
        // Regression: Claude Code 2.1.341 words the wait choice four ways, and a weekly limit
        // with no known reset time drew one the reader did not know, so the session sat on
        // the menu instead of moving to another harness.
        let menu = |wait: &str, rest: &[&str]| {
            let mut rows = vec![
                "  You've hit your weekly limit · What do you want to do?".to_string(),
                String::new(),
                " ❯ 1. Stop and wait for limit to reset".to_string(),
                format!("   2. {wait}"),
            ];
            rows.extend(rest.iter().map(|row| (*row).to_string()));
            rows.extend([
                String::new(),
                " Enter to confirm · Esc to cancel".to_string(),
            ]);
            assert!(model_limit_menu(&rows));
            limit_menu(&rows).is_some()
        };
        let funds = ["   3. Add funds to continue with usage credits"];
        for wait in [
            "Wait here, then continue automatically at 10pm",
            "Wait here, then continue automatically at Dec 14, 11pm when your usage limit resets",
            "Wait here, then continue automatically shortly",
            "Wait here, then continue automatically when the limit resets",
            "Wait here, then continue automatically when your usage limit resets",
        ] {
            assert!(menu(wait, &funds), "{wait}");
        }
        // Other choices depend on the plan and can change with the client.
        let w = "Wait here, then continue automatically when the limit resets";
        assert!(menu(w, &[]));
        assert!(menu(
            w,
            &[
                "   3. Switch to Opus",
                "   4. Add funds to continue with usage credits",
                "   5. Upgrade your plan",
            ]
        ));
        assert!(menu(
            w,
            &[
                "   3. Switch to Opus",
                "   4. Add funds",
                "   5. Upgrade your plan",
                "   6. Something else",
            ]
        ));
        // A cut-off or unknown label must never authorize a key.
        for wait in [
            "Wait here, then continue automatically",
            "Wait here, then continue automatically at",
            "Wait here, then continue automatically sometime",
            "Wait here",
        ] {
            assert!(!menu(wait, &funds), "{wait}");
        }
        // A wrapped wait choice is read whole.
        let wrapped = [
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue",
            "      automatically when the limit",
            "      resets",
            "   3. Add funds to continue with",
            "      usage credits",
            "",
            " Enter to confirm · Esc to cancel",
        ];
        assert!(model_limit_menu(&screen(&wrapped)));
    }

    #[test]
    fn a_free_reset_among_the_choices_doesnt_hide_the_limit_menu() {
        // Claude Code 2.1.357 adds its free resets to the choices.
        let state = |choices: &[&str]| {
            let mut rows = vec!["  What do you want to do?", ""];
            rows.extend_from_slice(choices);
            rows.extend_from_slice(&["", "  enter to confirm · esc to cancel"]);
            crate::classify_claude_code_lines(&screen(&rows))
        };
        let stop = "  ❯ 1. Stop and wait for limit to reset";
        let wait = "    2. Wait here, then continue automatically at Dec 26 at 1:45pm";
        let limit = crate::ClaudeCodeState::LimitDialog;
        assert_eq!(
            state(&[stop, wait, "    3. Switch to usage credits"]),
            limit
        );
        let without_wait = [
            stop,
            "    2. Use a weekly reset (1 left, until Jan 3)",
            "    3. Switch to usage credits",
        ];
        let every_choice = [
            stop,
            wait,
            "    3. Switch to Opus",
            "    4. Use a weekly reset (1 left, until Jan 3)",
            "    5. Switch to usage credits",
            "    6. Upgrade your plan",
        ];
        for choices in [&without_wait[..], &every_choice[..]] {
            assert_eq!(state(choices), limit, "{choices:?}");
        }
    }

    /// Put Claude Code 2.1.357's admin, funding, and reset labels, then an
    /// unfamiliar label, in the second position of the recorded menu.
    #[test]
    fn a_limit_menu_without_the_choice_to_wait_here_is_a_limit_menu() {
        for second in [
            "    2. Ask your admin for more usage",
            "    2. Add funds to continue with usage credits",
            "    2. Use a weekly reset (1 left, until Jan 3)",
            "    2. Another option",
        ] {
            let rows = screen(&[
                "❯ Now do the long task.",
                "  ⎿  You've hit your weekly limit · resets Dec 26 at 1:45pm (UTC)",
                "",
                "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔",
                "  What do you want to do?",
                "",
                "  ❯ 1. Stop and wait for limit to reset",
                second,
                "",
                "  enter to confirm · esc to cancel",
            ]);
            assert_eq!(
                crate::classify_claude_code_lines(&rows),
                crate::ClaudeCodeState::LimitDialog,
                "{second}"
            );
            assert_eq!(limit_menu(&rows), None, "{second}");
        }
    }

    #[test]
    fn only_one_explicit_wait_choice_can_receive_enter() {
        let mut rows = screen(&[
            "  What do you want to do?",
            "",
            "    1. Stop and wait for limit to reset",
            "  ❯ 2. Use a weekly reset (1 left, until Jan 3)",
            "    3. Wait here, then continue automatically at 10pm",
            "",
            "  enter to confirm · esc to cancel",
        ]);
        assert_eq!(
            limit_menu(&rows).unwrap().step_to_wait(),
            crate::FolderStep::MoveDown
        );
        rows[3] = "    2. Use a weekly reset (1 left, until Jan 3)".into();
        rows[4] = "  ❯ 3. Wait here, then continue automatically at 10pm".into();
        assert_eq!(
            limit_menu(&rows).unwrap().step_to_wait(),
            crate::FolderStep::Confirm
        );
        rows[3] = "    2. Wait here, then continue automatically shortly".into();
        assert!(model_limit_menu(&rows));
        assert_eq!(limit_menu(&rows), None);
    }

    #[test]
    fn the_question_about_the_monthly_spend_limit_sells_usage() {
        // Claude Code 2.1.357 asks this when paid usage reaches the limit for the month.
        let rows = screen(&[
            "  ❯ 1. Wait for limit to reset",
            "    2. Adjust monthly spend limit: remove limit",
            "",
            "  enter to confirm · esc to cancel",
        ]);
        assert!(crate::offers_paid_usage_lines(&rows));
        assert_eq!(
            crate::classify_claude_code_lines(&rows),
            crate::ClaudeCodeState::LimitDialog
        );
        assert_eq!(limit_menu(&rows), None);
    }

    #[test]
    fn claude_code_21345_lowercase_limit_menu_is_recognized() {
        // Regression: Claude Code 2.1.345 lowercased the footer hint to
        // `enter to confirm · esc to cancel`, so the limit menu was not recognized
        // and the session failed to rotate off an exhausted Claude login.
        let menu = [
            "────────────────────────────────────────────────────────────────",
            "What do you want to do?",
            "",
            "❯ 1. Stop and wait for limit to reset",
            "  2. Wait here, then continue automatically at Dec 14 at 7pm",
            "  3. Switch to usage credits",
            "",
            "enter to confirm · esc to cancel",
        ];
        let rows = screen(&menu);
        assert!(model_limit_menu(&rows));
        assert_eq!(
            limit_menu(&rows),
            Some(LimitMenu {
                selected: 0,
                wait: 1,
            })
        );
        assert_eq!(
            crate::classify_claude_code_lines(&rows),
            crate::ClaudeCodeState::LimitDialog
        );

        // Wrapped lowercase footer in a narrow terminal.
        let wrapped = [
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at Dec 14 at 7pm",
            "   3. Switch to usage credits",
            "",
            " enter to confirm · esc to",
            " cancel",
        ];
        assert!(model_limit_menu(&screen(&wrapped)));

        // Named model limit with lowercase footer.
        let named = [
            "  You've hit your Opus limit · resets Dec 14 at 7pm",
            "",
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at Dec 14 at 7pm",
            "   3. Switch to usage credits",
            "",
            " enter to confirm · esc to cancel",
        ];
        assert_eq!(
            limited_model(&screen(&named)),
            Some(LimitedModel::Named("Opus".to_string()))
        );
    }

    #[test]
    fn the_limit_menu_says_how_to_reach_the_choice_to_wait() {
        let menu = |pointer: usize| {
            let rows = [
                "Stop and wait for limit to reset",
                "Wait here, then continue automatically when the limit resets",
                "Add funds to continue with usage credits",
            ]
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let mark = if i == pointer { "❯" } else { " " };
                format!(" {mark} {}. {label}", i + 1)
            })
            .chain([
                String::new(),
                " Enter to confirm · Esc to cancel".to_string(),
            ])
            .collect::<Vec<_>>();
            limit_menu(&rows)
        };
        use crate::FolderStep::{Confirm, MoveDown, MoveUp};
        assert_eq!(menu(0).map(|m| m.step_to_wait()), Some(MoveDown));
        assert_eq!(menu(1).map(|m| m.step_to_wait()), Some(Confirm));
        // From the paid choice the pointer moves up, away from it, and Enter waits.
        assert_eq!(menu(2).map(|m| m.step_to_wait()), Some(MoveUp));
        assert_eq!(
            menu(2),
            Some(LimitMenu {
                selected: 2,
                wait: 1
            })
        );
        assert_eq!(
            limit_menu(&screen(&[" ❯ 1. Stop and wait", "   2. Upgrade plan"])),
            None
        );
    }

    #[test]
    fn the_model_limit_menu_names_the_model_its_heading_names() {
        let menu = |heading: &[&str]| {
            let mut rows = heading.to_vec();
            rows.extend_from_slice(&[
                "",
                " ❯ 1. Stop and wait for limit to reset",
                "   2. Wait here, then continue automatically at 10pm",
                "   3. Switch to usage credits",
                "",
                " Enter to confirm · Esc to cancel",
            ]);
            limited_model(&screen(&rows))
        };
        let named = |name: &str| Some(LimitedModel::Named(name.to_string()));
        // Claude Code 2.1.340 builds the heading from the model's name.
        assert_eq!(menu(&["  You've hit your Fable limit"]), named("Fable"));
        assert_eq!(
            menu(&["  You’ve hit your Opus limit · resets Mon 7pm"]),
            named("Opus")
        );
        assert_eq!(
            menu(&["⏺ Earlier reply.", "", "  You've hit your Sonnet limit."]),
            named("Sonnet")
        );
        // Claude Code 2.1.357 puts the refusal above the rule, sometimes
        // with blank rows between the last answer and the menu.
        let recent = |line| menu(&[line, "", "", "▔▔▔▔▔▔▔▔", "  What do you want to do?"]);
        assert_eq!(
            recent("  ⎿  You've hit your Opus limit · resets Mon at 7pm"),
            named("Opus")
        );
        assert_eq!(
            recent("  ⏺ You've hit your Opus limit · resets Mon at 7pm"),
            None
        );
        assert_eq!(
            recent("  ⎿  You've hit your weekly limit · resets Mon at 7pm"),
            None
        );
        // A narrow window wraps the heading.
        assert_eq!(
            menu(&["  You've hit your", "  Fable limit"]),
            named("Fable")
        );
        // The newer menu leaves the refusal in the conversation above its rule.
        let question = "  What do you want to do?";
        let notice = "  ⎿  You’ve hit your Sonnet limit · resets 10pm";
        assert_eq!(
            menu(&[
                "  ⎿  You’ve hit your Sonnet",
                "     limit · resets 10pm",
                "",
                RULE,
                question
            ]),
            named("Sonnet")
        );
        assert_eq!(menu(&[notice, RULE, question]), named("Sonnet"));
        let wait = "✻ Waiting for 2 background agents to finish";
        assert_eq!(
            menu(&[notice, "", wait, "", RULE, question]),
            named("Sonnet")
        );
        assert_eq!(
            limited_model(&composed(&[notice, "", wait, ""], &["❯ "], &STATUS)),
            named("Sonnet")
        );
        // The same inline refusal above the editor stops naming a model
        // once Claude continues on credits.
        let editor = |status: &[&str]| composed(&[notice], &["❯ "], status);
        assert_eq!(limited_model(&editor(&STATUS)), named("Sonnet"));
        assert_eq!(limited_model(&editor(&["  Now using usage credits"])), None);
        // A real wait menu can follow a tool that printed a different model's limit.
        for quote in ["⏺ Bash(cat notice.txt)", "⏺ The previous error was"] {
            assert_eq!(menu(&[quote, notice, "", RULE, question]), None);
            assert_eq!(
                limited_model(&composed(&[quote, notice], &["❯ "], &STATUS)),
                None
            );
        }
        assert_eq!(menu(&["⏺ You've hit your Opus limit"]), None);
        assert_eq!(menu(&["❯ You've hit your Opus limit"]), None);
        assert_eq!(menu(&["⏺ Bash(cat notice.txt)", notice]), None);
        assert_eq!(
            menu(&[RULE, "  You've hit your Fable limit"]),
            named("Fable")
        );
        for newer in [
            "❯ A new request",
            "⏺ A later answer",
            "  ⎿  You've hit your weekly limit · resets 10pm",
            "  ⎿  You've hit your Fable limit",
        ] {
            assert_eq!(menu(&[notice, newer, "", RULE, question]), None, "{newer}");
        }
        assert_eq!(menu(&[notice, "", question]), None);
        assert_eq!(menu(&[notice, "────", question]), None);
        // Older clients do not name the model.
        assert_eq!(
            menu(&["  You've hit your limit for this model."]),
            Some(LimitedModel::Unnamed)
        );
        // A heading that names no model, or none in view, may stand for a limit on the
        // whole account, so no model is read from it.
        for heading in [
            "  You've hit your usage limit",
            "  You've hit your monthly spend limit",
            "  You've hit your limit",
            "  Something else entirely",
        ] {
            assert_eq!(menu(&[heading]), None, "{heading}");
        }
        assert_eq!(menu(&[]), None);
        // A reply quoting the refusal is not a notice from the client.
        assert_eq!(
            limited_model(&screen(&[
                "⏺ You've hit your Fable limit",
                "",
                RULE,
                "❯ ",
                RULE,
            ])),
            None
        );
        assert_eq!(limited_model(&[]), None);
    }

    /// Claude Code 2.1.357 names the model above the question, in the conversation.
    #[test]
    fn the_model_is_read_from_the_refusal_above_the_limit_menu() {
        let menu = |refusal: &str, second: &str| {
            limited_model(&screen(&[
                "❯ Now do the long task.",
                refusal,
                "",
                "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔",
                "  What do you want to do?",
                "",
                "  ❯ 1. Stop and wait for limit to reset",
                second,
                "    3. Switch to usage credits",
                "",
                "  enter to confirm · esc to cancel",
            ]))
        };
        for second in [
            "    2. Wait here, then continue automatically at Dec 25 at 1:46pm",
            "    2. Ask your admin for more usage",
        ] {
            assert_eq!(
                menu(
                    "  ⎿  You've hit your Opus limit · resets Dec 25 at 1:46pm (UTC)",
                    second
                ),
                Some(LimitedModel::Named("Opus".to_string()))
            );
            // A limit on the whole login names no model.
            assert_eq!(
                menu(
                    "  ⎿  You've hit your weekly limit · resets Dec 25 at 1:46pm (UTC)",
                    second
                ),
                None
            );
        }
    }

    #[test]
    fn the_older_limit_menu_has_the_clients_own_numbered_choices() {
        let asked = |rows: &[&str]| legacy_limit_menu(&screen(rows));
        assert!(asked(&[
            "  Usage limit reached. What do you want to do?",
            "",
            " ❯ 1. Stop and wait",
            "   2. Switch to usage credits",
        ]));
        assert!(asked(&[
            "│ ❯ 1. Stop and wait for limit to reset │",
            "│   2. Buy extra usage                  │",
            "│   3. Upgrade plan                     │",
            "╰───────────────────────────────────────╯",
            "  Enter to confirm · Esc to cancel",
        ]));
        for rows in [
            // One choice, or four.
            &[" ❯ 1. Stop and wait"][..],
            &[
                " ❯ 1. Stop and wait",
                "   2. Upgrade plan",
                "   3. Buy extra usage",
                "   4. Upgrade your plan",
            ],
            // Not numbered from one, or not the client's labels.
            &[" ❯ 2. Stop and wait", "   3. Upgrade plan"],
            &[" ❯ Stop and wait", "   Upgrade plan"],
            &[" ❯ 1. Stop and wait", "   2. Keep going"],
            &[" ❯ 1. Stop and think", "   2. Upgrade plan"],
            // Something was drawn after the menu.
            &[
                " ❯ 1. Stop and wait",
                "   2. Upgrade plan",
                "",
                RULE,
                "❯ ",
                RULE,
            ],
            &[" ❯ 1. Stop and wait", "   2. Upgrade plan", "me@host app %"],
            &[],
        ] {
            assert!(!asked(rows), "{rows:?}");
        }
    }

    /// Claude Code 2.1.357 can show background work under a refusal.
    /// These rows come from separate frames in the helper recordings.
    #[test]
    fn a_refusal_above_a_row_about_background_agents_stops_the_session() {
        use crate::ClaudeCodeState::{ClientResetWait, EmptyInputBox, Unknown, Working};
        let mut rows = screen(&[
            "❯ Now do the long task.",
            "  ⎿  You've hit your weekly limit · resets Dec 26 at 2:02pm (UTC)",
            "",
            "✻ Waiting for 1 background agent to finish",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents",
        ]);
        assert_eq!(crate::classify_claude_code_lines(&rows), ClientResetWait);
        for status in [
            "✻ Waiting for 2 background agents to finish",
            "✻ Waiting for 1 dynamic workflow to finish",
        ] {
            rows[3] = status.into();
            assert_eq!(crate::classify_claude_code_lines(&rows), ClientResetWait);
        }
        for other in [
            "⏺ Waiting for 1 background agent to finish",
            "  ✻ Waiting for 1 background agent to finish",
            "✻ Waiting for 0 background agents to finish",
            "✻ Waiting for 1 background agent to finish later",
        ] {
            rows[3] = other.into();
            assert_eq!(
                crate::classify_claude_code_lines(&rows),
                EmptyInputBox,
                "{other}"
            );
        }
        rows[3] = "✻ Waiting for 1 background agent to finish".into();
        rows[6] = "❯ draft".into();
        assert_eq!(crate::classify_claude_code_lines(&rows), Unknown);
        rows[6] = "❯ ".into();
        rows[8] = "  esc to interrupt".into();
        assert_eq!(crate::classify_claude_code_lines(&rows), Working);
        rows[8] = "  ? for shortcuts".into();
        rows[0] = "⏺ Bash(cat notice.txt)".into();
        assert_eq!(crate::classify_claude_code_lines(&rows), EmptyInputBox);
    }

    /// These refusals use Claude Code 2.1.357's strings in synthetic frames.
    #[test]
    fn refusals_without_a_reset_time_stop_the_session() {
        for words in [
            "You've hit your org's monthly spend limit · contact your admin to increase it",
            "You've hit your channel's monthly spend limit.",
            "You're out of usage credits. /model to switch models.",
            "The organization you're using is out of usage credits for Claude Code · Whoever manages its billing can add credits",
        ] {
            let refusal = format!("  ⎿  {words}");
            let rows = screen(&[
                "❯ ship the patch",
                &refusal,
                "",
                RULE,
                "❯ ",
                RULE,
                "  ? for shortcuts",
            ]);
            assert_eq!(
                crate::classify_claude_code_lines(&rows),
                crate::ClaudeCodeState::ClientResetWait,
                "{words}"
            );
        }
        let first = "  ⎿  You’ve hit your org’s monthly spend limit ·";
        assert!(
            inline_limit_notice(&screen(&[first, "     contact your admin to increase it"]))
                .is_some()
        );
        assert!(inline_limit_notice(&screen(&[first, "     contact your admin"])).is_none());
    }

    #[test]
    fn inline_synthetic_limit_notice_above_composer_reads_as_client_reset_wait() {
        let inline = screen(&[
            "❯ ship the patch",
            "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm (America/New_York)",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]);
        assert_eq!(
            crate::classify_claude_code_lines(&inline),
            crate::ClaudeCodeState::ClientResetWait
        );

        let wrapped = screen(&[
            "❯ ship the patch",
            "  ⎿  You’ve hit your weekly limit · /upgrade or",
            "     /usage-credits to continue",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]);
        assert_eq!(
            crate::classify_claude_code_lines(&wrapped),
            crate::ClaudeCodeState::ClientResetWait
        );

        // Quoted text without `⎿`, or an inline limit followed by a subsequent reply, stays
        // an ordinary idle composer.
        let quoted = screen(&[
            "⏺ You've hit your weekly limit · resets Dec 18 at 3pm (America/New_York)",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]);
        assert_eq!(
            crate::classify_claude_code_lines(&quoted),
            crate::ClaudeCodeState::EmptyInputBox
        );

        let superseded = screen(&[
            "❯ ship the patch",
            "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm",
            "⏺ Resumed after reset.",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]);
        assert_eq!(
            crate::classify_claude_code_lines(&superseded),
            crate::ClaudeCodeState::EmptyInputBox
        );

        // Narrow panes wrap the two-sentence synthetic limit notice across three or four
        // lines under `⎿`.
        let narrow_wrapped = screen(&[
            "❯ continue",
            "  ⎿ \u{a0}Found 18 new diagnostic issues in 8 files (ctrl+o to",
            "     expand)",
            "  ⎿ \u{a0}You've hit your Fable limit · resets Dec 21 at 7pm",
            "     (America/Puerto_Rico)",
            "     /usage-credits to finish what you’re working on.",
            "",
            RULE,
            "❯\u{a0}",
            RULE,
            "  week 52% (resets Mon 19:00)",
        ]);
        assert_eq!(
            limited_model(&narrow_wrapped),
            Some(LimitedModel::Named("Fable".into()))
        );
        assert_eq!(
            crate::classify_claude_code_lines(&narrow_wrapped),
            crate::ClaudeCodeState::ClientResetWait
        );

        // Right-aligned chrome notices drawn directly above the composer's top rule (such
        // as installed-update or clipboard hints) do not hide an inline limit notice.
        for banner in [
            "               ✔ Update installed · /restart to apply",
            " ✔ Update installed · /restart to apply",
            "                       Image in clipboard · ctrl+v to paste",
            "                                           ● high · /effort",
        ] {
            let with_banner = screen(&[
                "❯ continue",
                "  ⎿ \u{a0}You've hit your Fable limit · resets Dec 21 at 7pm (America/Puerto_Rico)",
                "     /usage-credits to finish what you’re working on.",
                banner,
                RULE,
                "❯\u{a0}",
                RULE,
                "  week 52% (resets Mon 19:00)",
            ]);
            assert_eq!(
                crate::classify_claude_code_lines(&with_banner),
                crate::ClaudeCodeState::ClientResetWait,
                "banner directly below inline limit: {banner}"
            );

            let narrow_with_banner = screen(&[
                "❯ continue",
                "  ⎿ \u{a0}You've hit your Fable limit · resets Dec 21 at",
                "     7pm (America/Puerto_Rico)",
                "     /usage-credits to finish what you’re working",
                "     on.",
                "",
                banner,
                RULE,
                "❯\u{a0}",
                RULE,
                "  week 52% (resets Mon 19:00)",
            ]);
            assert_eq!(
                crate::classify_claude_code_lines(&narrow_with_banner),
                crate::ClaudeCodeState::ClientResetWait,
                "narrow wrapped inline limit above banner: {banner}"
            );
        }

        // Arbitrary deeply indented lines or collapsed tool output must not be stripped as
        // chrome banners or treated as inline limit notices.
        for non_limit in [
            vec![
                "❯ ship the patch",
                "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm",
                "⏺ Resumed with an indented snippet:",
                "          let ok = true;",
                RULE,
                "❯ ",
                RULE,
                "  ? for shortcuts",
            ],
            vec![
                "⏺ Bash(cargo test)",
                "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm",
                "         ^ assertion failed: expected EmptyInputBox",
                RULE,
                "❯ ",
                RULE,
                "  ? for shortcuts",
            ],
            vec![
                "❯ ship the patch",
                "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm",
                "",
                "        Total: 42 passed",
                RULE,
                "❯ ",
                RULE,
                "  ? for shortcuts",
            ],
            vec![
                "⏺ Bash(cat fixture.txt)",
                "  ⎿  You've hit your weekly limit · resets Dec 18 at 3pm",
                "     … +12 lines (ctrl+o to expand)",
                "",
                RULE,
                "❯ ",
                RULE,
                "  ? for shortcuts",
            ],
        ] {
            assert_eq!(
                crate::classify_claude_code_lines(&screen(&non_limit)),
                crate::ClaudeCodeState::EmptyInputBox,
                "{non_limit:?}"
            );
        }
    }
}
