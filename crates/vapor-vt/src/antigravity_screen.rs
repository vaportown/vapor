// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Antigravity (`agy`) screens, recognised by where their rows sit.
//!
//! Every control `agy` waits on is the last thing on its screen: the folder question and
//! the command approval end in their key row, and the composer sits between two rules above
//! the footer. Messages in the scrollback cannot be the last control on the screen.
//!
//! No rule here needs ink: every one is about which rows are where.

use crate::question::{Kind, MAX_BYTES, MAX_ROWS, Question, option, position, safe};
use crate::rows::{
    contains_ci, eq_norm_str, eq_norm_words, eq_norm_words_iter, hint_eq_clauses,
    hint_starts_with_clauses, is_dialog_hint, is_hint_separator, reach, starts_with_ci,
    strip_prefix_norm_words, text_width,
};

/// Rows of the screen's tail a control is read from.
const TAIL_ROWS: usize = 20;
/// Rows of the screen's tail the composer can occupy when a long draft wraps on a narrow terminal.
const COMPOSER_TAIL_ROWS: usize = 48;
/// A confirmed menu must leave the warning within reach of the input guard.
pub(crate) const LIMIT_ROWS: usize = 32;

pub(super) const ACCEPT: &str = "Yes, I trust this folder";
const DECLINE: &str = "No, exit";
const TRUST: &str = "Do you trust the contents of this project?";
const LOCATION: &str = "Accessing workspace:";
const RUN: &str = "Yes, run command";
const CANCEL: &str = "No, cancel";

/// The last `N` rows with text, trimmed, top to bottom, and where they start in the array: a
/// screen with fewer rows leaves the front unused.
fn tail_n<const N: usize>(lines: &[String]) -> ([&str; N], usize) {
    let mut rows = [""; N];
    let mut at = N;
    for line in lines.iter().rev() {
        let row = line.trim();
        if row.is_empty() {
            continue;
        }
        at -= 1;
        rows[at] = row;
        if at == 0 {
            break;
        }
    }
    (rows, at)
}

fn tail(lines: &[String]) -> ([&str; TAIL_ROWS], usize) {
    tail_n::<TAIL_ROWS>(lines)
}

/// Whether `row` names the client's model, as its last row does.
pub(crate) fn model_footer(row: &str) -> bool {
    footer_model(row).is_some()
}

/// Whether `row` is the client's last row with something before the model. A choice of models
/// has rows that start with one.
pub(crate) fn mode_footer(row: &str) -> bool {
    footer_model(row).is_some_and(|(before, _)| !before.is_empty())
}

/// What stands before the model in the client's last row, and the model:
/// `auto · Gemini 4 Carbon · medium`. The mode can be missing. The level, the quota, and other
/// agents can follow.
fn footer_model(row: &str) -> Option<(&str, &str)> {
    let mut before = "";
    row.split(is_hint_separator)
        .map(str::trim)
        .find_map(|part| {
            let named = ends_in_mode(before)
                || ["Gemini ", "Claude ", "GPT ", "GPT-OSS "]
                    .iter()
                    .any(|name| starts_with_ci(part, name));
            let found = (named && !part.is_empty()).then_some((before, part));
            before = part;
            found
        })
}

/// Whether the client's last row names the key that stops a turn. With a message in its queue
/// it names the key that edits the message instead, while the turn goes on.
fn works(footer: &str) -> bool {
    strip_prefix_norm_words(footer, "esc to cancel").is_some()
        || strip_prefix_norm_words(footer, "press")
            .is_some_and(|rest| contains_ci(rest, "to edit queued"))
}

/// The client's keys can stand to the left of the mode.
fn ends_in_mode(text: &str) -> bool {
    text.split_whitespace().next_back().is_some_and(|word| {
        ["auto", "plan", "accept-edits"]
            .iter()
            .any(|mode| word.eq_ignore_ascii_case(mode))
    })
}

/// Bind a retry to the complete notice above its editor, even as the draft
/// replaces the empty prompt. Text in the draft cannot supply the error ID.
pub(crate) fn gemini_editor(lines: &[String]) -> Option<String> {
    let footer = lines.iter().rev().find(|line| !line.trim().is_empty())?;
    let (before, model) = footer_model(footer)?;
    if !ends_in_mode(before)
        || !starts_with_ci(model, "Gemini ")
        || command_approval(lines)
        || subagent_approval_cue(lines).is_some()
    {
        return None;
    }
    let rows = read_composer_rows(lines, false)?;
    // A changed footer cannot restore the third-party allowance or pay a bill.
    if matches!(rows.limit?.scope, Scope::ThirdParty | Scope::Billing) {
        return None;
    }
    quota_id(rows.before)
}

/// A changed refusal can cancel a pending retry before the footer is drawn.
/// Only a visible Gemini footer can authorize typing or submitting a retry.
pub(crate) fn editor_refusal(lines: &[String]) -> Option<String> {
    let rows = read_composer_rows(lines, false)?;
    rows.limit?;
    quota_id(rows.before)
}

/// The folder question as `agy` draws it.
pub(crate) struct FolderReading {
    pub folder: String,
    pub selected: usize,
}

/// The index of the choice that trusts. `agy` draws it first.
pub(crate) const FOLDER_ACCEPT: usize = 0;

/// Antigravity breaks a path at a space, after a hyphen, or at the right edge.
/// Only join adjacent rows where the next word would not fit. The last row
/// must leave room, since a cut-off path could name a different folder.
fn workspace_path(rows: &[String], columns: Option<usize>) -> Option<String> {
    let (last, wrapped) = rows.split_last()?;
    if rows.len() > 8 || !rows[0].starts_with('/') || columns.is_some_and(|w| reach(last) >= w) {
        return None;
    }
    let mut path = String::new();
    for (row, next) in wrapped.iter().zip(&rows[1..]) {
        let width = columns?;
        let used = text_width(row);
        let space = used < width && !row.ends_with('-');
        let word = next.split_whitespace().next()?;
        if used > width || used + usize::from(space) + text_width(word) <= width {
            return None;
        }
        path.push_str(row);
        if space {
            path.push(' ');
        }
    }
    path.push_str(last);
    Some(path)
}

/// The folder question ends in two choices with one pointer and a key row.
/// The workspace path and the question above them each occupy a paragraph.
pub(crate) fn folder_question(lines: &[String], columns: Option<usize>) -> Option<FolderReading> {
    let (rows, from) = tail(lines);
    let rows = &rows[from..];
    let footer = rows.last().is_some_and(|row| model_footer(row));
    let rows = &rows[..rows.len() - usize::from(footer)];
    let [body @ .., yes, no, keys] = rows else {
        return None;
    };
    if !hint_eq_clauses(keys, &["↑/↓ navigate", "enter confirm"]) {
        return None;
    }
    let (yes_pointed, yes_label) = yes
        .strip_prefix("> ")
        .map_or((false, *yes), |rest| (true, rest));
    let (no_pointed, no_label) = no
        .strip_prefix("> ")
        .map_or((false, *no), |rest| (true, rest));
    if yes_pointed == no_pointed
        || !eq_norm_words(yes_label, ACCEPT)
        || !eq_norm_words(no_label, DECLINE)
    {
        return None;
    }
    let selected = usize::from(no_pointed);
    let header = body.iter().rposition(|row| eq_norm_words(row, LOCATION))?;
    let location = lines.iter().rposition(|row| eq_norm_words(row, LOCATION))?;
    let mut paragraphs = lines[location + 1..]
        .split(|row| row.trim().is_empty())
        .filter(|part| !part.is_empty());
    let name = paragraphs.next()?;
    let heading = paragraphs.next()?;
    if !eq_norm_words_iter(heading.iter().flat_map(|row| row.split_whitespace()), TRUST) {
        return None;
    }
    let details = body.get(header + 1 + name.len() + heading.len()..)?;
    if !details.is_empty()
        && !eq_norm_words_iter(
            details.iter().flat_map(|row| row.split_whitespace()),
            "Antigravity CLI requires permission to read, edit, and execute files here.",
        )
    {
        return None;
    }
    Some(FolderReading {
        folder: workspace_path(name, columns)?,
        selected,
    })
}

/// The command approval, when it is the last thing on the screen: the client's question
/// under the command it asks about, its numbered choices (two to four) with one pointer,
/// its key row and the working footer. Any other menu, and this one with a reworded first
/// or last choice, is not read.
pub(crate) fn command_approval(lines: &[String]) -> bool {
    let (rows, from) = tail(lines);
    let [body @ .., hint, footer] = &rows[from..] else {
        return false;
    };
    let footer_ok = strip_prefix_norm_words(footer, "esc to cancel").is_some()
        || (strip_prefix_norm_words(footer, "? for shortcuts").is_none() && model_footer(footer));
    if !hint_starts_with_clauses(hint, &["↑/↓ navigate", "tab amend"]) || !footer_ok {
        return false;
    }
    let Some(question) = body
        .iter()
        .rposition(|row| eq_norm_words(row, "Run this command?"))
    else {
        return false;
    };
    if !body[..question]
        .iter()
        .any(|row| eq_norm_words(row, "Requesting permission for:"))
    {
        return false;
    }
    let mut options = 0usize;
    let mut selected = false;
    let mut saw_cancel = false;
    for row in &body[question + 1..] {
        let (active, row) = row
            .strip_prefix("> ")
            .map_or((false, *row), |rest| (true, rest));
        let Some((digit, label)) = row.split_once(". ") else {
            if options >= 2 && !saw_cancel {
                continue; // One of the explanatory persistent labels wrapped.
            }
            return false;
        };
        if saw_cancel || digit.parse::<usize>().ok() != Some(options + 1) {
            return false;
        }
        let expected = if options == 0 {
            eq_norm_words(label, RUN)
        } else if eq_norm_words(label, CANCEL) {
            saw_cancel = true;
            true
        } else if options <= 2 {
            strip_prefix_norm_words(label, "Yes, and always allow in this conversation").is_some()
                || strip_prefix_norm_words(label, "Yes, and always allow for commands").is_some()
        } else {
            false
        };
        if !expected {
            return false;
        }
        if active && std::mem::replace(&mut selected, true) {
            return false;
        }
        options += 1;
    }
    selected && saw_cancel && (2..=4).contains(&options)
}

/// An active subagent approval cue drawn in Antigravity's status/tray area (below the
/// composer or in the active tray row immediately above the composer, paired with its
/// `ctrl+k` shortcut). Never matches typed drafts inside the composer or prose in
/// scrollback.
pub(crate) fn subagent_approval_cue(lines: &[String]) -> Option<&str> {
    let (tail, from) = tail_n::<COMPOSER_TAIL_ROWS>(lines);
    let rows = &tail[from..];
    let footer = *rows.last()?;
    let working = works(footer);
    let has_client_footer = strip_prefix_norm_words(footer, "? for shortcuts").is_some()
        || working
        || model_footer(footer);
    if !has_client_footer {
        return None;
    }
    // Require a composer bottom rule so ordinary terminal scrollback cannot pose as the
    // Antigravity status chrome.
    let bottom_rule = rows.iter().rposition(|row| lower_rule(row))?;
    // 1. Check rows below the bottom composer rule (footer / status bar).
    let footer_region = &rows[bottom_rule + 1..];
    if footer_region.iter().any(|row| contains_ctrl_k(row))
        && let Some(cue) = footer_region
            .iter()
            .copied()
            .find(|row| is_subagent_approval_text(row))
    {
        return Some(cue);
    }
    // The tray occupies two physical rows above the composer. Searching
    // nonempty lines here can promote old output across a blank separator.
    if !working {
        return None;
    }
    composer_rows(lines)?
        .tray
        .iter()
        .map(|row| row.trim())
        .find(|row| has_inline_ctrl_k_cue(row) && is_subagent_approval_text(row))
}

fn contains_ctrl_k(row: &str) -> bool {
    contains_ci(row, "ctrl+k") || contains_ci(row, "ctrl-k")
}

fn has_inline_ctrl_k_cue(row: &str) -> bool {
    contains_ci(row, "· ctrl+k")
        || contains_ci(row, "· ctrl-k")
        || contains_ci(row, "ctrl+k approve")
        || contains_ci(row, "ctrl-k approve")
        || contains_ci(row, "ctrl+k review")
        || contains_ci(row, "ctrl-k review")
        || contains_ci(row, "ctrl+k to approve")
        || contains_ci(row, "ctrl-k to approve")
}

fn is_subagent_approval_text(row: &str) -> bool {
    contains_ci(row, "needs approval")
        || contains_ci(row, "waiting for approval")
        || contains_ci(row, "pending approval")
        || (contains_ctrl_k(row)
            && (contains_ci(row, "approve") || contains_ci(row, "review subagent")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Composer {
    Empty,
    UsageLimit,
    Draft,
    WorkingEmpty,
    WorkingDraft,
}

fn rule(row: &str) -> bool {
    row.chars().take(12).count() == 12 && row.chars().all(|c| c == '─')
}

/// [queue.unsure] Antigravity reports the first question even after
/// moving to another page. Read only the numbered prompt between its
/// rule and the list. A write-in editor has a different key row.
pub(crate) fn question_panel(
    lines: &[String],
    screen: Option<&crate::VtScreen>,
) -> Option<Question> {
    let end = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let footer = lines[end].trim();
    // At 40 columns the left side loses the end of "cancel".
    let (cancel, status) = footer.split_once("  ")?;
    if !matches!(
        cancel,
        "esc to can" | "esc to canc" | "esc to cance" | "esc to cancel"
    ) || !status.ends_with(" needs you · alt+[ agents")
        || !status.contains("⚑ ")
    {
        return None;
    }
    let rows = &lines[(end + 1).saturating_sub(MAX_ROWS)..end];
    let (keys, panel) = rows.split_last()?;
    let editing = hint_eq_clauses(keys, &["enter submit", "esc back"])
        || hint_eq_clauses(keys, &["enter submit all", "esc back"]);
    // Cut off the editor before looking for a heading. A paste can
    // contain a title, options or even a copy of the entire question.
    let (panel, draft) = if editing {
        let at = panel
            .iter()
            .position(|row| row.trim_end() == "  Your answer:")?;
        (&panel[..at], Some(&panel[at + 1..]))
    } else if hint_starts_with_clauses(keys, &["↑/↓ navigate"]) {
        (panel, None)
    } else {
        return None;
    };
    // The word Question can also stand alone inside the prompt.
    let top = panel
        .windows(2)
        .rposition(|pair| pair[0].trim_end() == "Question" && rule(pair[1].trim_end()))?;
    let panel = &panel[top + 2..];
    let [gap, first, rest @ ..] = panel else {
        return None;
    };
    if !gap.trim().is_empty()
        || panel.iter().map(String::len).sum::<usize>() > MAX_BYTES
        || !panel.iter().all(|s| safe(s))
    {
        return None;
    }
    let (index, title) = first.strip_prefix("Question ")?.split_once(": ")?;
    let (nth, total) = index.split_once('/')?;
    if position(nth.as_bytes())? > position(total.as_bytes())? || title.trim().is_empty() {
        return None;
    }
    // [queue.unsure] Numbered examples and quotes belong to the prompt.
    // Only the final block before the keys or editor can be the menu.
    let last = rest.iter().rposition(|s| !s.trim().is_empty())?;
    let gap = rest[..last].iter().rposition(|s| s.trim().is_empty())?;
    let more = &rest[..gap];
    if !question_options(&rest[gap + 1..=last], editing)
        || more.iter().any(|row| question_control(row))
    {
        return None;
    }
    let body = std::iter::once(title.trim())
        .chain(more.iter().map(|s| s.trim()))
        .collect::<Vec<_>>()
        .join("\n");
    let prompt = body
        .split("\n\n")
        .map(|s| s.replace('\n', " "))
        .collect::<Vec<_>>()
        .join("\n\n");
    let heading = end - rows.len() + top + 3;
    if let Some(s) = screen.filter(|s| s.bold_lead(heading))
        && let Some(page) = answer_field(s, &prompt, index, &rest[gap + 1..=last], draft, end - 1)
    {
        return Some(page);
    }
    Some(Question::preview(Kind::Antigravity, prompt, body))
}

// [queue.changed] Keep the page number, the labels and the focus.
// An answer may have the same words as a label on the previous page.
fn answer_field(
    screen: &crate::VtScreen,
    prompt: &str,
    index: &str,
    rows: &[String],
    draft: Option<&[String]>,
    keys: usize,
) -> Option<Question> {
    use crate::question::{Editor, Native};
    let mut labels = Vec::<String>::new();
    let mut checked = Vec::new();
    let mut selected = 0;
    let mut many = None;
    for (i, row) in rows.iter().enumerate() {
        let choice = if let Some(s) = row.strip_prefix("> ") {
            selected = labels.len() + 1;
            s
        } else if let Some(s) = row.strip_prefix("  ") {
            s
        } else {
            let label = labels.last_mut()?;
            label.push(' ');
            label.push_str(row.trim());
            continue;
        };
        if i + 1 == rows.len() {
            break;
        }
        let (_, label) = option(choice)?;
        let (boxes, label) = if let Some(s) = label.strip_prefix("[x] ") {
            checked.push(labels.len());
            (true, s)
        } else if let Some(s) = label.strip_prefix("[ ] ") {
            (true, s)
        } else {
            (false, label)
        };
        if many.replace(boxes).is_some_and(|m| m != boxes) {
            return None;
        }
        labels.push(label.to_owned());
    }
    let mut viewport = None;
    let (editor, text) = if let Some(rows) = draft {
        let n = rows
            .iter()
            .rposition(|s| !s.trim().is_empty())
            .map_or(1, |i| i + 1);
        let parts: Vec<_> = rows
            .get(..n)?
            .iter()
            .map(|s| {
                if s.is_empty() {
                    Some("")
                } else {
                    s.strip_prefix("  ")
                }
            })
            .collect::<Option<_>>()?;
        let mut text = parts.last()?.to_string();
        let editor = crate::question::editing(
            screen,
            keys - rows.len(),
            2,
            &parts,
            &mut text,
            screen.cursor_shown(),
        )?;
        // [queue.unsure] A full third row may have scrolled earlier
        // text away. A soft wrap can also hide spaces. Only a wider
        // draw can establish the exact words in either case.
        if parts.len() > 1 {
            if parts.len() > 3 || !parts.iter().all(|part| safe(part)) {
                return None;
            }
            let mut visible = parts[..parts.len() - 1]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            visible.push(text);
            viewport = Some(visible);
            (Editor::Viewport, String::new())
        } else {
            (editor, text)
        }
    } else {
        (Editor::Menu, String::new())
    };
    let options = labels.join("\n");
    let mut page = Native {
        first: 1,
        labels,
        selected,
        checks: many?.then_some(checked),
        editor,
    }
    .panel(Kind::Antigravity, prompt, &options, index, text)?;
    if let Some(rows) = viewport {
        page.private = rows;
    }
    Some(page)
}

// A partial redraw can leave the previous page, including its private
// editor, above a new menu. Never join the two into a prompt.
fn question_control(row: &str) -> bool {
    let row = row.trim_end();
    row == "  Your answer:"
        || hint_starts_with_clauses(row, &["↑/↓ navigate"])
        || row
            .strip_prefix("Question ")
            .and_then(|s| s.split_once(':'))
            .and_then(|(page, _)| page.split_once('/'))
            .is_some_and(|(n, total)| {
                [n, total]
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            })
        || matches!(
            option(row.trim_start_matches([' ', '>'])),
            Some((_, "Write-in..."))
        )
}

// Wrapped labels start at the left margin. They don't count as choices
// and none of the options or the write-in belongs to the prompt.
fn question_options(options: &[String], editing: bool) -> bool {
    let last = options.len().saturating_sub(1);
    let mut count = 0;
    let mut selected = None;
    for (i, row) in options.iter().enumerate() {
        let row = if let Some(row) = row.strip_prefix("> ") {
            if selected.replace(i).is_some() {
                return false;
            }
            row
        } else if let Some(row) = row.strip_prefix("  ") {
            row
        } else if count > 0 && i < last && !row.trim().is_empty() {
            continue;
        } else {
            return false;
        };
        count += 1;
        if !matches!(option(row), Some((n, label)) if n == count && (i == last) == (label == "Write-in..."))
        {
            return false;
        }
    }
    (3..=33).contains(&count) && selected.is_some_and(|i| !editing || i == last)
}

/// The rule under the editor. In Antigravity's settings the person can let it say how full the
/// context is: `──────────────────── ctx 42% ──`.
fn lower_rule(row: &str) -> bool {
    rule(row)
        || row
            .split_once(" ctx ")
            .is_some_and(|(left, right)| rule(left) && right.ends_with('─'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Individual,
    ThirdParty,
    Model,
    Billing,
}

/// What Antigravity refused and how long it says to wait from the first sight of this ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AntigravityLimit {
    scope: Scope,
    pub reset_after_secs: Option<u64>,
}

impl AntigravityLimit {
    #[must_use]
    pub fn third_party_only(self) -> bool {
        self.scope == Scope::ThirdParty
    }

    #[must_use]
    pub fn model_only(self) -> bool {
        self.scope == Scope::Model
    }
}

const INDIVIDUAL_LIMIT: AntigravityLimit = AntigravityLimit {
    scope: Scope::Individual,
    reset_after_secs: None,
};

impl crate::VtScreen {
    /// Read the current refusal. A draft, a working turn, or a partial redraw hides it.
    #[must_use]
    pub fn antigravity_limit(&self) -> Option<AntigravityLimit> {
        if !self.frame_complete() || !self.drawn_since_resize() {
            return None;
        }
        let lines = self.visible_lines();
        match composer_rows(&lines) {
            Some(rows) => rows.limit,
            None => menu_confirms_limit(&lines).then_some(INDIVIDUAL_LIMIT),
        }
    }
}

/// The CLI writes the refusal at the left margin, then its error ID and one blank
/// row above the editor. An answer quoting the warning is indented. The service
/// can leave the transcript at the last successful tool call.
fn quota_refusal(before: &[String], menu: Option<&QuotaMenu<'_>>) -> Option<AntigravityLimit> {
    let [body @ .., gap] = before else {
        return None;
    };
    if !gap.trim().is_empty() {
        return None;
    }
    // Allow word wrapping in the notice and a split ID in a narrow pane.
    let rows = &body[body.len().saturating_sub(12)..];
    let start = rows.iter().rposition(|row| row.starts_with("⚠ "))?;
    let block = &rows[start..];
    if block
        .iter()
        .any(|row| row.is_empty() || row.starts_with(char::is_whitespace))
    {
        return None;
    }
    let id = block.iter().position(|row| row.starts_with(ID_LABEL))?;
    if !error_id(&block[id..]) {
        return None;
    }
    let notice = &block[..id];
    if quota_with_clock(notice, menu) {
        return Some(INDIVIDUAL_LIMIT);
    }
    menu.is_none().then(|| usage_limit(notice))?
}

/// The client sets the name of the person's plan before "quota limit.".
const REACHED_QUOTA: &str = "⚠ You've reached your";

const SHORT_LIMITS: &[(Scope, &str)] = &[
    (
        Scope::Model,
        "⚠ You have exhausted your quota on this model.",
    ),
    (Scope::Individual, "⚠ 5-hour usage limit reached"),
    (
        Scope::Billing,
        "⚠ Your AI credits balance is too low to continue.",
    ),
    (
        Scope::Billing,
        "⚠ Your organization's prepaid balance is insufficient. Contact your administrator to add funds.",
    ),
    (
        Scope::Billing,
        "⚠ your organization's AI spending limit was reached; ask your admin to raise it",
    ),
];

const TIMED_LIMITS: &[(Scope, &str)] = &[
    (
        Scope::Individual,
        "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in",
    ),
    (
        Scope::ThirdParty,
        "⚠ Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in",
    ),
    (
        Scope::ThirdParty,
        "⚠ 5-hour third-party usage limit reached. Switch to Gemini models or wait for your limit to reset. Resets in",
    ),
    (
        Scope::Model,
        "⚠ You have exhausted your capacity on this model. Your quota will reset after",
    ),
];

/// The first sentence can appear before the reset time or error ID.
pub(crate) fn limit_openings() -> impl Iterator<Item = &'static str> {
    SHORT_LIMITS
        .iter()
        .chain(TIMED_LIMITS)
        .map(|&(_, text)| text.split_inclusive('.').next().unwrap_or(text))
        .chain([REACHED_QUOTA])
}

/// Whether `words` can name a plan, such as "Google AI Pro". A new plan can have any name.
fn names_plan<'a>(words: impl Iterator<Item = &'a str> + Clone) -> bool {
    words.clone().count() <= 4
        && words
            .flat_map(str::chars)
            .all(|c| c.is_ascii_alphanumeric())
}

/// The words of the plan in "⚠ You've reached your Google AI Pro quota limit.". Some logins
/// get the sentence without one.
fn reached_quota<'a, I>(mut words: I) -> Option<I>
where
    I: DoubleEndedIterator<Item = &'a str> + Clone,
{
    let ends = words.next_back() == Some("limit.") && words.next_back() == Some("quota");
    let starts = REACHED_QUOTA
        .split(' ')
        .all(|want| words.next().is_some_and(|word| eq_norm_str(word, want)));
    (ends && starts && names_plan(words.clone())).then_some(words)
}

/// Whether `row` offers another plan, as in "Upgrade to AI Ultra".
fn offers_plan(row: &str) -> bool {
    row.strip_prefix("Upgrade to ")
        .is_some_and(|plan| names_plan(plan.split_whitespace()))
}

fn usage_limit(rows: &[String]) -> Option<AntigravityLimit> {
    let mut words = rows.iter().flat_map(|line| line.split_whitespace());
    if reached_quota(words.clone()).is_some() {
        return Some(INDIVIDUAL_LIMIT);
    }
    if let Some(&(scope, _)) = SHORT_LIMITS
        .iter()
        .find(|(_, text)| eq_norm_words_iter(words.clone(), text))
    {
        return Some(AntigravityLimit {
            scope,
            reset_after_secs: None,
        });
    }
    let time = words.next_back()?.strip_suffix('.')?;
    let seconds = reset_seconds(time)?;
    let &(scope, _) = TIMED_LIMITS
        .iter()
        .find(|(_, text)| eq_norm_words_iter(words.clone(), text))?;
    Some(AntigravityLimit {
        scope,
        reset_after_secs: Some(seconds),
    })
}

fn reset_seconds(mut time: &str) -> Option<u64> {
    if time.is_empty() {
        return None;
    }
    let mut seconds = 0u64;
    for (unit, factor) in [('d', 86_400), ('h', 3_600), ('m', 60), ('s', 1)] {
        if let Some((digits, rest)) = time.split_once(unit) {
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            seconds = seconds.checked_add(digits.parse::<u64>().ok()?.checked_mul(factor)?)?;
            time = rest;
        }
    }
    time.is_empty().then_some(seconds)
}

/// The notice omits the year, so February can have 29 days. The date
/// identifies the refusal on screen. The provider meter supplies the reset.
fn pro_reset_date(month: &str, day: &str) -> bool {
    let last = match month {
        "Feb" => 29,
        "Apr" | "Jun" | "Sep" | "Nov" => 30,
        "Jan" | "Mar" | "May" | "Jul" | "Aug" | "Oct" | "Dec" => 31,
        _ => return false,
    };
    day.len() <= 2
        && day.bytes().all(|b| b.is_ascii_digit())
        && day.parse::<u8>().is_ok_and(|d| (1..=last).contains(&d))
}

const ULTRA_EXPLANATION: &str =
    "You can upgrade to a Google AI Ultra plan to receive higher rate limits.";

struct QuotaMenu<'a> {
    plan: &'a str,
    reset: &'a str,
    upgrade: &'a str,
    explained: bool,
}

/// The menu must agree with the refusal, including the full reset and upgrade offer.
fn quota_with_clock(rows: &[String], menu: Option<&QuotaMenu<'_>>) -> bool {
    let offer = rows
        .iter()
        .position(|row| row.trim_end().strip_suffix(':').is_some_and(offers_plan));
    let notice = &rows[..offer.unwrap_or(rows.len())];
    let explanation = notice
        .iter()
        .position(|row| row.starts_with("You can upgrade "));
    if let Some(at) = explanation
        && (offer.is_none_or(|i| rows[i].trim_end() != "Upgrade to AI Ultra:")
            || !eq_norm_words_iter(
                notice[at..].iter().flat_map(|row| row.split_whitespace()),
                ULTRA_EXPLANATION,
            ))
    {
        return false;
    }
    let mut words = notice[..explanation.unwrap_or(notice.len())]
        .iter()
        .flat_map(|line| line.split_whitespace());
    let Some(period @ ("AM" | "PM")) = words.next_back().and_then(|w| w.strip_suffix('.')) else {
        return false;
    };
    let Some(clock) = words.next_back() else {
        return false;
    };
    let Some((hours, minutes)) = clock.split_once(':') else {
        return false;
    };
    let menu_reset = menu.map(|m| m.reset);
    let matches_menu = if words.clone().next_back() == Some("at") {
        words.next_back();
        let (Some(day), Some(month)) = (words.next_back(), words.next_back()) else {
            return false;
        };
        pro_reset_date(month, day)
            && menu_reset.is_none_or(|reset| {
                reset
                    .split_whitespace()
                    .eq([month, day, "at", clock, period])
            })
    } else {
        menu_reset.is_none_or(|reset| reset.split_whitespace().eq([clock, period]))
    };
    if !matches_menu
        || hours.len() > 2
        || !hours.bytes().all(|b| b.is_ascii_digit())
        || !matches!(hours.parse::<u8>(), Ok(1..=12))
        || !matches!(minutes.as_bytes(), [b'0'..=b'5', b'0'..=b'9'])
    {
        return false;
    }
    if words.next_back() != Some("Resets") {
        return false;
    }
    let Some(plan) = reached_quota(words) else {
        return false;
    };
    let Some(offer) = offer else {
        return menu.is_none();
    };
    let link: String = rows[offer + 1..].iter().map(|row| row.trim_end()).collect();
    menu.is_none_or(|m| {
        m.plan.split_whitespace().eq(plan)
            && rows[offer].trim_end().strip_suffix(':') == Some(m.upgrade)
            && m.explained == explanation.is_some()
    }) && link.starts_with("https://antigravity.google/")
        && link.ends_with("utm_campaign=argon_cli_limit")
        && !link.contains(char::is_whitespace)
}

const MENU_KEYS: &str = "Keyboard: ↑/↓ Navigate enter Select esc Close";

/// The plan in the menu's heading, such as "Quota limit reached (Google AI Pro)".
fn menu_plan(row: &str) -> Option<&str> {
    let plan = strip_prefix_norm_words(row.trim(), "Quota limit reached")?;
    plan.trim().strip_prefix('(')?.strip_suffix(')')
}

/// The cursor can move below both paid options. Keep the menu off limits
/// even when its selection or the refusal above it has changed.
pub(crate) fn limit_menu<'a>(rows: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    // A wrapped caption can put the heading above the usual paid choices.
    let mut tail = rows.rev().take(LIMIT_ROWS);
    let (Some(_), Some(""), Some(keys)) = (tail.next(), tail.next(), tail.next()) else {
        return false;
    };
    eq_norm_words(keys, MENU_KEYS) && tail.any(|row| menu_plan(row).is_some())
}

/// The menu replaces the shortcuts below an empty editor. It can confirm
/// a refusal but cannot accept a retry, even with a Gemini footer.
fn menu_confirms_limit(lines: &[String]) -> bool {
    let Some(end) = lines.iter().rposition(|row| !row.trim().is_empty()) else {
        return false;
    };
    const OPTIONS: [&str; 5] = [
        "Add AI credits",
        "Purchase top-up credits in your browser",
        "Switch model",
        "Continue with another available model (/model)",
        "Not now",
    ];
    let start = (end + 1).saturating_sub(LIMIT_ROWS);
    let [body @ .., wait, gap, keys, space, footer] = &lines[start..=end] else {
        return false;
    };
    if !eq_norm_words(keys, MENU_KEYS) || works(footer.trim()) || !model_footer(footer) {
        return false;
    }
    let (body, options) = body.split_at(body.len().saturating_sub(OPTIONS.len()));
    let Some(selected) = body
        .iter()
        .rposition(|row| row.trim_start().starts_with("> "))
    else {
        return false;
    };
    let (body, description) = body.split_at(selected + 1);
    let [editor @ .., bottom, title, heading, blank, choice] = body else {
        return false;
    };
    let Some(upgrade) = choice.trim().strip_prefix("> ").filter(|s| offers_plan(s)) else {
        return false;
    };
    let words = description.iter().flat_map(|row| row.split_whitespace());
    let explained = eq_norm_words_iter(words.clone(), ULTRA_EXPLANATION);
    if !explained && !eq_norm_words_iter(words, "Higher rate limits and faster quota refreshes") {
        return false;
    }
    let Some(plan) = menu_plan(heading) else {
        return false;
    };
    if [blank, gap, space].iter().any(|row| !row.trim().is_empty())
        || !eq_norm_words(title, "Antigravity CLI quota limit reached")
        || description.iter().any(|row| row.trim().is_empty())
        || !options
            .iter()
            .zip(OPTIONS)
            .all(|(row, want)| eq_norm_words(row, want))
    {
        return false;
    }
    let Some(reset) = wait.trim().strip_prefix("Wait until quota resets ") else {
        return false;
    };
    let Some(top) = editor.iter().rposition(|row| rule(row.trim())) else {
        return false;
    };
    let menu = QuotaMenu {
        plan,
        reset,
        upgrade,
        explained,
    };
    let input = &editor[top + 1..];
    input.iter().all(|row| !row.trim().is_empty())
        && empty_input(input, true) == Some(true)
        && lower_rule(bottom.trim())
        && reach(editor[top].trim()) == reach(bottom.trim())
        && quota_refusal(&editor[..top], Some(&menu)).is_some()
}

const ID_LABEL: &str = "Error ID:";

fn error_id_parts(rows: &[String]) -> Option<impl Iterator<Item = &str>> {
    let (line, rest) = rows.split_first()?;
    let first = line.strip_prefix(ID_LABEL)?.trim();
    Some(
        std::iter::once(first).chain(
            rest.iter()
                .map(|row| row.trim_end())
                .take_while(|row| !row.is_empty()),
        ),
    )
}

/// Called after the complete notice and composer have been recognized.
pub(crate) fn quota_id(lines: &[String]) -> Option<String> {
    let start = lines.iter().rposition(|line| line.starts_with(ID_LABEL))?;
    Some(error_id_parts(&lines[start..])?.collect())
}

/// Antigravity appends the decimal step number to an error UUID.
fn error_id(rows: &[String]) -> bool {
    let Some(parts) = error_id_parts(rows) else {
        return false;
    };
    let mut id = parts.flat_map(str::bytes);
    for i in 0..37 {
        let valid = match i {
            8 | 13 | 18 | 23 | 36 => id.next() == Some(b'-'),
            _ => id.next().is_some_and(|b| b.is_ascii_hexdigit()),
        };
        if !valid {
            return false;
        }
    }
    id.next().is_some_and(|b| b.is_ascii_digit()) && id.all(|b| b.is_ascii_digit())
}

pub(crate) struct ComposerRows<'a> {
    pub state: Composer,
    limit: Option<AntigravityLimit>,
    pub input: &'a [String],
    pub width: usize,
    before: &'a [String],
    tray: &'a [String],
}

/// The composer at the bottom of the screen. Requires both rules around the active input
/// and, for an empty one, the client's footer. Messages rendered in the scrollback cannot
/// be the last composer on the current screen.
pub(crate) fn composer_rows(lines: &[String]) -> Option<ComposerRows<'_>> {
    read_composer_rows(lines, true)
}

/// Whether `lines`, a screen without the footer, end in the editor.
pub(crate) fn ends_in_editor(lines: &[String]) -> bool {
    read_composer_rows(lines, false).is_some()
}

/// Whether the last row stands right under the editor and ends where the editor's rule ends.
/// The client aligns its model to that edge. Beside a draft the keys are gone, and the mode
/// can be missing, too.
fn ends_with_the_rule(rows: &[String]) -> bool {
    matches!(rows, [.., end, last]
        if lower_rule(end.trim()) && reach(end.trim_end()) == reach(last.trim_end()))
}

/// Antigravity can show its mode hint in an empty editor even with the quota menu open.
fn empty_input(input: &[String], allow_hint: bool) -> Option<bool> {
    let line = input.first()?.trim().strip_prefix('>')?.trim();
    if input.len() == 1 && line.is_empty() {
        return Some(true);
    }
    let words = std::iter::once(line)
        .chain(input.iter().skip(1).map(|row| row.trim()))
        .flat_map(str::split_whitespace);
    Some(
        allow_hint
            && [
                "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
                "Plan mode: research & plan only (shift+tab to cycle)",
                "Accept-edits mode: file edits auto-approved (shift+tab to cycle)",
            ]
            .iter()
            .any(|hint| eq_norm_words_iter(words.clone(), hint)),
    )
}

fn read_composer_rows(lines: &[String], require_idle_footer: bool) -> Option<ComposerRows<'_>> {
    let end = lines.iter().rposition(|row| !row.trim().is_empty())? + 1;
    let start = end.saturating_sub(COMPOSER_TAIL_ROWS);
    let rows = &lines[start..end];
    let footer = rows.last()?.trim();
    let shortcuts = strip_prefix_norm_words(footer, "? for shortcuts").is_some();
    let working = works(footer);
    let known_footer = shortcuts || working || mode_footer(footer);
    // An aligned key hint can occupy the model's column. Only the leading
    // cancel shortcut belongs to a running turn.
    if is_dialog_hint(strip_prefix_norm_words(footer, "esc to cancel").unwrap_or(footer)) {
        return None;
    }
    let shown_footer = known_footer || ends_with_the_rule(rows);
    let [body @ .., end] = &rows[..rows.len() - usize::from(shown_footer)] else {
        return None;
    };
    if !lower_rule(end.trim()) {
        return None;
    }
    let top = body.iter().rposition(|row| rule(row.trim()))?;
    let input = &body[top + 1..];
    let top = start + top;
    let with_rows = |state| ComposerRows {
        state,
        limit: None,
        input,
        width: end.trim_end().chars().count(),
        before: &lines[..top],
        tray: &lines[top.saturating_sub(2)..top],
    };
    let is_empty = empty_input(input, shortcuts || working)?;
    if working {
        return Some(with_rows(if is_empty {
            Composer::WorkingEmpty
        } else {
            Composer::WorkingDraft
        }));
    }
    // The client draws the model first and the mode a frame later.
    if is_empty && !known_footer && require_idle_footer {
        return None;
    }
    let mut rows = with_rows(if is_empty {
        Composer::Empty
    } else {
        Composer::Draft
    });
    // Only a retry already in progress can consult the notice above a draft.
    if is_empty || !require_idle_footer {
        rows.limit = quota_refusal(rows.before, None);
        if is_empty && rows.limit.is_some() {
            rows.state = Composer::UsageLimit;
        }
    }
    Some(rows)
}

pub(crate) fn composer(lines: &[String]) -> Option<Composer> {
    composer_rows(lines)
        .map(|rows| rows.state)
        .or_else(|| menu_confirms_limit(lines).then_some(Composer::UsageLimit))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────────────────────────";
    const FOOTER: &str = "? for shortcuts                       auto · Gemini 4 Carbon · medium";
    const WORKING: &str = "esc to cancel                         auto · Gemini 4 Carbon · medium";

    fn screen(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    proptest::proptest! {
        #[test]
        fn reset_delays_keep_every_unit(days in 0u64..7, hours in 0u64..24, minutes in 0u64..60, seconds in 0u64..60) {
            let time = format!("{days}d{hours}h{minutes}m{seconds}s");
            let total = ((days * 24 + hours) * 60 + minutes) * 60 + seconds;
            proptest::prop_assert_eq!(reset_seconds(&time), Some(total));
        }
    }

    #[test]
    fn short_quota_and_billing_refusals_need_an_error_id() {
        for (notice, scope) in [
            ("⚠ You've reached your quota limit.", Scope::Individual),
            (
                "⚠ You've reached your Google AI Pro quota limit.",
                Scope::Individual,
            ),
            (
                "⚠ You've reached your Google AI Ultra quota limit.",
                Scope::Individual,
            ),
            (
                "⚠ You've reached your Google AI Plus quota limit.",
                Scope::Individual,
            ),
            (
                "⚠ You've reached your quota limit. Resets 1:25 PM.",
                Scope::Individual,
            ),
            (
                "⚠ You've reached your Team Standard quota limit. Resets Jan 8 at 1:25 PM.",
                Scope::Individual,
            ),
            (
                "⚠ You've reached your Google AI Ultra quota limit. Resets 9:05 AM.",
                Scope::Individual,
            ),
            ("⚠ 5-hour usage limit reached", Scope::Individual),
            (
                "⚠ Your AI credits balance is too low to continue.",
                Scope::Billing,
            ),
            (
                "⚠ Your organization's prepaid balance is insufficient. Contact your administrator to add funds.",
                Scope::Billing,
            ),
            (
                "⚠ your organization's AI spending limit was reached; ask your admin to raise it",
                Scope::Billing,
            ),
        ] {
            let mut rows = screen(&[
                notice,
                "Error ID: 11111111-2222-4333-8444-555555555555-1234",
                "",
                RULE,
                ">",
                RULE,
                FOOTER,
            ]);
            let limit = composer_rows(&rows).unwrap().limit.unwrap();
            assert_eq!(limit.scope, scope, "{notice}");
            assert_eq!(limit.reset_after_secs, None);
            if scope == Scope::Billing {
                assert_eq!(gemini_editor(&rows), None);
            }
            rows.remove(1);
            assert_eq!(composer(&rows), Some(Composer::Empty), "{notice}");
        }
        for other in [
            "⚠ You've reached your goal. Check your quota limit.",
            "⚠ You've reached your first milestone of the day: the quota limit.",
            "⚠ You've reached your Google AI Plus quota limit",
            "⚠ You've reached your Google AI Plus quota.",
            "⚠ You've reached your Google AI Plus quota limit. Resets later.",
            "⚠ You've reached the Google AI Plus quota limit.",
        ] {
            let rows = screen(&[
                other,
                "Error ID: 11111111-2222-4333-8444-555555555555-1234",
                "",
                RULE,
                ">",
                RULE,
                FOOTER,
            ]);
            assert_eq!(composer(&rows), Some(Composer::Empty), "{other}");
        }
    }

    #[test]
    fn a_third_party_limit_survives_wrapping_but_cannot_authorize_an_opus_retry() {
        let rows = screen(&[
            "⚠ 5-hour third-party usage limit reached.",
            "Switch to Gemini models or wait for your",
            "limit to reset. Resets in 1h3s.",
            "Error ID: 11111111-2222-4333-8444-",
            "555555555555-1234",
            "",
            RULE,
            ">",
            RULE,
            FOOTER,
        ]);
        assert_eq!(composer(&rows), Some(Composer::UsageLimit));
        assert_eq!(gemini_editor(&rows), None);
        assert_eq!(
            composer_rows(&rows)
                .unwrap()
                .limit
                .unwrap()
                .reset_after_secs,
            Some(3603)
        );
        for (index, replacement) in [
            (2, "limit to reset. Resets in 3s1h."),
            (2, "limit to reset. Resets in 18446744073709551615h."),
            (4, "555555555555-"),
            (5, "Another turn"),
            (7, "> unfinished"),
            (9, WORKING),
        ] {
            let mut changed = rows.clone();
            changed[index] = replacement.into();
            assert_ne!(
                composer(&changed),
                Some(Composer::UsageLimit),
                "{replacement}"
            );
            assert!(composer_rows(&changed).unwrap().limit.is_none());
        }
    }

    fn question() -> Vec<&'static str> {
        vec![
            "Accessing workspace:",
            "",
            "/tmp/vapor-fixture/project",
            "",
            TRUST,
            "",
            "Antigravity CLI requires permission to read, edit, and execute files here.",
            "",
            "> Yes, I trust this folder",
            "  No, exit",
            "",
            "  ↑/↓ Navigate · enter Confirm",
        ]
    }

    fn folder(rows: &[&str]) -> Option<(String, usize)> {
        let rows = screen(rows);
        folder_question(&rows, Some(120)).map(|q| (q.folder, q.selected))
    }

    #[test]
    fn the_folder_question_is_the_last_thing_on_the_screen() {
        let live = question();
        assert_eq!(
            folder(&live),
            Some(("/tmp/vapor-fixture/project".to_string(), 0))
        );
        // The client's last row can be drawn under it, with or without a mode.
        for footer in [
            "                          auto · Gemini 4 Carbon · medium",
            "                                 Gemini 4 Carbon · medium",
            "                                   Claude Opus 5.5 (High)",
        ] {
            let mut footed = live.clone();
            footed.push(footer);
            assert!(folder(&footed).is_some(), "{footer}");
        }
        let mut moved = live.clone();
        moved[8] = "  Yes, I trust this folder";
        moved[9] = "> No, exit";
        assert_eq!(folder(&moved).map(|q| q.1), Some(1));

        for (row, text) in [
            // No pointer, two pointers, other labels.
            (8, "  Yes, I trust this folder"),
            (9, "> No, exit"),
            (8, "> Yes, I trust this folder and every subfolder"),
            (8, "> Yes"),
            (9, "  No"),
            (11, "  ↑/↓ Navigate"),
            (4, "Do you trust this project?"),
            (0, "Workspace:"),
            (6, "Also trust the parent directory."),
            // An unrelated second row or a missing name is not read.
            (3, "/a-second-row"),
            (2, ""),
        ] {
            let mut rows = live.clone();
            rows[row] = text;
            assert_eq!(folder(&rows), None, "{text}");
        }
        // Quoted above the composer, or with anything else drawn under it.
        let mut quoted = live.clone();
        quoted.extend_from_slice(&["", RULE, ">", RULE, FOOTER]);
        assert_eq!(folder(&quoted), None);
        let mut printed = live.clone();
        printed.push("me@host %");
        assert_eq!(folder(&printed), None);
        assert_eq!(folder(&[]), None);

        // A name that reaches the last column may have been cut off.
        let rows = screen(&live);
        assert!(folder_question(&rows, Some(27)).is_some());
        assert!(folder_question(&rows, Some(26)).is_none());
        assert!(folder_question(&rows, None).is_some());
    }

    fn approval() -> Vec<&'static str> {
        vec![
            "● Ran (/usr/bin/printf hello) (ctrl+o to expand)",
            "",
            "Command",
            RULE,
            "",
            "Requesting permission for:",
            "   /usr/bin/printf hello",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with '/usr/bin/printf'",
            "  3. Yes, and always allow for commands that start with '/usr/bin/printf' (Persist to",
            "     settings.json)",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            WORKING,
        ]
    }

    #[test]
    fn the_command_approval_is_the_clients_exact_menu() {
        let live = approval();
        assert!(command_approval(&screen(&live)));
        let mut moved = live.clone();
        moved[9] = "  1. Yes, run command";
        moved[13] = "> 4. No, cancel";
        assert!(command_approval(&screen(&moved)));

        for (row, text) in [
            (9, "  1. Yes, run command"),
            (10, "> 2. Yes, and always allow in this conversation"),
            (9, "> 1. Yes, run every command"),
            (13, "  4. No"),
            (13, "  3. No, cancel"),
            (8, "Run it?"),
            (5, "Asking about:"),
            (15, "  ↑/↓ Navigate · enter Confirm"),
            (16, FOOTER),
            (12, "     An unexpected row"),
        ] {
            let mut rows = live.clone();
            rows[row] = text;
            if row == 12 {
                // A row between the first two choices belongs to neither.
                rows.swap(10, 12);
            }
            assert!(!command_approval(&screen(&rows)), "{text}");
        }
        // Quoted above the composer.
        let mut quoted = live.clone();
        quoted.truncate(16);
        quoted.extend_from_slice(&["", RULE, ">", RULE, FOOTER]);
        assert!(!command_approval(&screen(&quoted)));
        assert!(!command_approval(&screen(&["Approve command? Yes / No"])));
        assert!(!command_approval(&[]));

        // A three-choice menu (without the persistent settings.json option) is also read.
        let three = vec![
            "Command",
            RULE,
            "Requesting permission for:",
            "   cargo test",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'cargo'",
            "  3. No, cancel",
            "  ↑/↓ Navigate · tab Amend",
            WORKING,
        ];
        assert!(command_approval(&screen(&three)));
    }

    #[test]
    fn subagent_approval_cue_reads_tray_and_footer_but_ignores_drafts() {
        let in_tray = screen(&[
            "  subagent-1 needs approval for cargo test · ctrl+k approve",
            RULE,
            ">",
            RULE,
            WORKING,
        ]);
        assert_eq!(
            subagent_approval_cue(&in_tray),
            Some("subagent-1 needs approval for cargo test · ctrl+k approve")
        );

        let in_footer = screen(&[
            RULE,
            ">",
            RULE,
            "  worker-2 waiting for approval · ctrl+k review subagent",
            WORKING,
        ]);
        assert_eq!(
            subagent_approval_cue(&in_footer),
            Some("worker-2 waiting for approval · ctrl+k review subagent")
        );

        // Text typed inside the composer must never trigger.
        let in_draft = screen(&[
            RULE,
            "> subagent-1 needs approval · ctrl+k approve",
            RULE,
            FOOTER,
        ]);
        assert_eq!(subagent_approval_cue(&in_draft), None);

        // Old scrollback far above the composer must not trigger.
        let in_scrollback = screen(&[
            "  subagent-1 needs approval · ctrl+k approve",
            "  some reply line 1",
            "  some reply line 2",
            "  some reply line 3",
            RULE,
            ">",
            RULE,
            FOOTER,
        ]);
        assert_eq!(subagent_approval_cue(&in_scrollback), None);

        // Prose immediately above the composer without an inline ctrl+k cue must not
        // trigger even if the footer mentions ctrl+k or esc to cancel.
        let prose_above_composer = screen(&[
            "The subagent needs approval before merging the PR.",
            RULE,
            ">",
            RULE,
            "esc to cancel · ctrl+k shortcuts      auto · Gemini 4 Carbon · medium",
        ]);
        assert_eq!(subagent_approval_cue(&prose_above_composer), None);

        // Without a composer bottom rule and genuine Antigravity footer, plain output
        // mentioning ctrl+k must never match.
        let plain_output = screen(&[
            "subagent-1 needs approval for cargo test · ctrl+k approve",
            "press ctrl+k to continue",
        ]);
        assert_eq!(subagent_approval_cue(&plain_output), None);

        // Idle composer (`? for shortcuts`, not working) must not fire on text above
        // the top rule.
        let idle_above = screen(&[
            "  subagent-1 needs approval for cargo test · ctrl+k approve",
            RULE,
            ">",
            RULE,
            FOOTER,
        ]);
        assert_eq!(subagent_approval_cue(&idle_above), None);
    }

    #[test]
    fn the_composer_sits_between_two_rules_above_the_footer() {
        let read = |rows: &[&str]| composer(&screen(rows));
        assert_eq!(read(&[RULE, ">", RULE, FOOTER]), Some(Composer::Empty));
        assert_eq!(
            read(&[
                "> an earlier message",
                "",
                "  The reply.",
                "",
                RULE,
                "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
                RULE,
                FOOTER,
            ]),
            Some(Composer::Empty)
        );
        // A narrow terminal wraps the hint.
        assert_eq!(
            read(&[
                RULE,
                "> Plan mode: research & plan only",
                "  (shift+tab to cycle)",
                RULE,
                "? for shortcuts",
            ]),
            Some(Composer::Empty)
        );
        assert_eq!(
            read(&[RULE, ">", RULE, "    auto · Gemini 4 Carbon · medium"]),
            Some(Composer::Empty)
        );
        assert_eq!(
            read(&["⣷  Generating...", RULE, ">", RULE, WORKING]),
            Some(Composer::WorkingEmpty)
        );
        assert_eq!(
            read(&["⣷  Generating...", RULE, "> /btw Vapor: hi", RULE, WORKING]),
            Some(Composer::WorkingDraft)
        );
        // A narrow terminal has room for the keys only, or for the start of them.
        for queued in [
            "  Press up to edit queued messages     auto · Gemini 4 Carbon · medium",
            "  Press up to edit queued messages            Gemini 4 Carbon · medium",
            "  Press ctrl+e to edit queued messages",
            "  Press up to edit queued mess",
        ] {
            for (draft, state) in [
                (">", Composer::WorkingEmpty),
                ("> And one more.", Composer::WorkingDraft),
            ] {
                assert_eq!(read(&[RULE, draft, RULE, queued]), Some(state), "{queued}");
            }
        }
        for draft in [
            &[RULE, "> fix the build", RULE, FOOTER][..],
            &[RULE, ">", "", RULE, FOOTER],
            &[RULE, "> one", "  two", RULE, FOOTER],
            // The hint counts only under the shortcuts footer.
            &[
                RULE,
                "> Plan mode: research & plan only (shift+tab to cycle)",
                RULE,
                "    auto · Gemini 4 Carbon · medium",
            ],
        ] {
            assert_eq!(read(draft), Some(Composer::Draft), "{draft:?}");
        }
        for other in [
            // No footer the client draws, no rules, or something else at the bottom.
            &[RULE, ">", RULE][..],
            &[">", FOOTER],
            &[RULE, ">", RULE, FOOTER, "me@host %"],
            &[RULE, "quoted", RULE, FOOTER],
            &["────────", ">", "────────", FOOTER],
            &[],
        ] {
            assert_eq!(read(other), None, "{other:?}");
        }
    }

    /// The refusals Antigravity CLI 1.6.3 drew at a used-up quota. The first two are the
    /// service's words, the last the client's own.
    #[test]
    fn every_recorded_quota_refusal_is_a_usage_limit() {
        for notice in [
            "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 40s.",
            "⚠ You have exhausted your capacity on this model. Your quota will reset after 44s.",
            "⚠ You have exhausted your quota on this model.",
        ] {
            let rows = screen(&[
                "> Go on with the next one.",
                "",
                notice,
                "Error ID: 0d370265-b835-4f15-9961-ece82dcae5ca-3",
                "",
                RULE,
                ">",
                RULE,
                "? for shortcuts                             Gemini 3.8 Flash · high",
            ]);
            assert_eq!(composer(&rows), Some(Composer::UsageLimit), "{notice}");
        }
    }

    /// The client's last row: `keys` at the left, `model` at the edge where the rule ends.
    fn last_row(keys: &str, model: &str) -> String {
        let gap = reach(RULE) - reach(keys);
        format!("{keys}{model:>gap$}")
    }

    /// No mode stands there on an account without auto mode, or when the person wants to be
    /// asked. The keys leave with the first letter, so only the model stays.
    #[test]
    fn a_draft_needs_no_mode_and_no_known_model_under_it() {
        for (keys, model) in [
            ("", "Gemini 4 Carbon · high"),
            ("", "Claude Opus 5.5 (High)"),
            ("", "Another model · high"),
            ("", "Gemini 4 Carbon · high · ▅ 60%(4d)"),
            ("", "plan · Claude Opus 5.5 (High) · ▅ 60%(4d)"),
            ("", "Claude Opus 5.5 (High) · ⚑ 1 needs you · alt+[ agents"),
            ("press ctrl+c again to exit", "Gemini 4 Carbon · high"),
        ] {
            let last = last_row(keys, model);
            for draft in [
                &[RULE, "> Do the small task.", RULE, &last][..],
                &[RULE, "> One line", "  and another", RULE, &last],
            ] {
                assert_eq!(composer(&screen(draft)), Some(Composer::Draft), "{draft:?}");
            }
        }
        // A row that ends somewhere else belongs to a list under the editor.
        for other in ["/model  Set a model", "Gemini 4 Carbon · high"] {
            let rows = screen(&[RULE, "> /mod", RULE, other]);
            assert_eq!(composer(&rows), None, "{other}");
        }
    }

    #[test]
    fn the_rule_under_the_editor_can_say_how_full_the_context_is() {
        for context in ["ctx 0%", "ctx 100%", "ctx 420k/1M"] {
            let left = "─".repeat(reach(RULE) - reach(context) - 4);
            let under = format!("{left} {context} ──");
            let model = last_row("", "A model · high");
            for (draft, last, state) in [
                (">", FOOTER, Composer::Empty),
                (">", WORKING, Composer::WorkingEmpty),
                ("> fix the build", FOOTER, Composer::Draft),
                ("> fix the build", &model, Composer::Draft),
            ] {
                let rows = screen(&[RULE, draft, &under, last]);
                assert_eq!(composer(&rows), Some(state), "{rows:?}");
            }
            // The upper rule says nothing.
            assert_eq!(composer(&screen(&[&under, ">", RULE, FOOTER])), None);
        }
        // A draft that names the key is no request.
        let cue = "Subagent needs approval · ctrl+k approve";
        let under = format!("{} ctx 3% ──", "─".repeat(40));
        let draft = format!("> {cue}");
        let rows = screen(&[RULE, &draft, &under, WORKING]);
        assert_eq!(subagent_approval_cue(&rows), None);
        let rows = screen(&[RULE, ">", &under, cue, WORKING]);
        assert_eq!(subagent_approval_cue(&rows), Some(cue));
    }

    /// The client draws the model first and the mode a frame later.
    #[test]
    fn an_empty_editor_needs_the_keys_or_a_mode_under_it() {
        for model in ["Gemini 4 Carbon · high", "Claude Opus 5.5 (High)"] {
            let empty = |last: String| composer(&screen(&[RULE, ">", RULE, &last]));
            assert_eq!(empty(last_row("", model)), None);
            assert_eq!(empty(last_row("press ctrl+c again to exit", model)), None);
            assert_eq!(
                empty(last_row("? for shortcuts", model)),
                Some(Composer::Empty)
            );
            assert_eq!(
                empty(last_row("", &format!("accept-edits · {model}"))),
                Some(Composer::Empty)
            );
        }
    }

    #[test]
    fn the_last_row_names_a_model_after_a_mode_or_a_known_one() {
        for (row, before, model) in [
            ("auto · Gemini 4 Carbon · medium", "auto", "Gemini 4 Carbon"),
            ("plan · Another model", "plan", "Another model"),
            (
                "esc to cancel     accept-edits · Claude Opus · high",
                "esc to cancel     accept-edits",
                "Claude Opus",
            ),
            (
                "auto · Another model · high · ▅ 60%(4d)",
                "auto",
                "Another model",
            ),
            ("Gemini 4 Hydrogen · low", "", "Gemini 4 Hydrogen"),
            ("Claude Opus 5.5 (High)", "", "Claude Opus 5.5 (High)"),
            ("GPT-OSS 120B (Medium)", "", "GPT-OSS 120B (Medium)"),
            (
                "Gemini 4 Carbon · high · ⚑ 1 needs you · alt+[ agents",
                "",
                "Gemini 4 Carbon",
            ),
        ] {
            assert_eq!(footer_model(row), Some((before, model)), "{row}");
            assert_eq!(mode_footer(row), !before.is_empty(), "{row}");
        }
        for row in [
            "one · two",
            "medium",
            "auto ·  · medium",
            "The Gemini models",
            // Codex's last row.
            "GPT-6.2-Astra high · ~/work",
            "",
        ] {
            assert!(!model_footer(row), "{row}");
        }
    }
}
