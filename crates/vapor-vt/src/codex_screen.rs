// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Codex screens, recognised by where their rows sit.
//!
//! Codex asks about a folder on a screen of its own. The heading is its first row, the key
//! row is its last, and the numbered choices sit directly above that. A conversation that
//! quotes the question has the client's banner above it and its editor below, so the quoted
//! rows are never the whole screen.
//!
//! Everything else is read from the bottom of the screen: the editor row, the status rows
//! under it, and the one block the client draws directly above it. History above that block
//! is conversation whatever it says.
//!
//! No rule here needs ink: every one is about which rows are where.

use crate::rows::{
    contains_ci, ends_with_ci, eq_norm_str, eq_norm_words, eq_norm_words_iter, hint_eq_clauses,
    is_blank, is_decorative, is_dialog_hint, is_hint_separator, menu_option, norm_char,
    split_once_hint_sep, split_once_norm, starts_with_ci, strip_box_frame, strip_prefix_ci,
    strip_prefix_norm, strip_prefix_norm_words, strip_suffix_norm, text_width,
};

const HEADING: &str = "Folder access";
/// The choice that grants access. It is compared with a whole label, never searched for.
pub(super) const ACCEPT_LABEL: &str = "Trust and continue";
/// The body opens with the question. Here it only ends the folder name above it: a small
/// terminal leaves no blank row between the two.
const QUESTION_PREFIX: &str = "Trust this folder?";
/// Below a repository's root the client notes which folder its answer is saved for.
const NOTE_PREFIX: &str = "Note:";
const POINTER: &str = "› ";
const INDENT: &str = "  ";
/// The marks Codex draws before its editor's draft.
const PROMPTS: [char; 2] = ['›', '»'];

fn is_folder_keys(line: &str) -> bool {
    hint_eq_clauses(line, &["enter continue", "esc back"])
        || hint_eq_clauses(line, &["enter continue", "esc back", "⌃c quit"])
}

/// The folder question as Codex draws it.
pub(crate) struct FolderReading {
    /// The session's own folder, without whitespace. `None` when a short terminal drops it.
    pub own: Option<String>,
    /// The repository root the answer is saved for, when the session starts below it.
    pub root: Option<String>,
    pub selected: usize,
    pub accept: usize,
    pub choice_count: usize,
}

struct Choice<'a> {
    selected: bool,
    number: Option<u32>,
    label: &'a str,
}

/// `› 1. Label` under the pointer and `  2. Label` otherwise. The mark is in the first
/// column.
fn parse_choice(line: &str) -> Option<Choice<'_>> {
    let (selected, rest) = match line.strip_prefix(POINTER) {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix(INDENT)?),
    };
    let (digit, label) = rest.split_once(". ")?;
    let label = label.trim_end();
    if digit.len() != 1 || label.is_empty() || label.starts_with(' ') {
        return None;
    }
    Some(Choice {
        selected,
        number: digit.chars().next().and_then(|c| c.to_digit(10)),
        label,
    })
}

/// The folders named between the heading and the body: the session's own, and the
/// repository root the answer is saved for when the session starts below it. A long name
/// wraps over several rows. A short terminal shortens one and drops the other.
fn named_folders(rows: &[String]) -> (Option<String>, Option<String>) {
    enum At {
        Own,
        Root,
        Heading,
        Note,
        Body,
    }
    let (mut own, mut root) = (String::new(), String::new());
    let mut at = At::Heading;
    for row in rows {
        let text = row.trim();
        if strip_prefix_norm_words(text, QUESTION_PREFIX).is_some() {
            break;
        }
        if strip_prefix_norm_words(text, NOTE_PREFIX).is_some() {
            at = At::Note;
            continue;
        }
        let name = text.chars().filter(|c| !c.is_whitespace());
        at = match (at, text.is_empty(), text.starts_with('/')) {
            (At::Heading, true, _) => At::Heading,
            // The session's folder follows the heading at once.
            (At::Heading, false, true) | (At::Own, false, _) => {
                own.extend(name);
                At::Own
            }
            // The note runs on until the root's name.
            (At::Note, _, false) => At::Note,
            (At::Note, _, true) | (At::Root, false, _) => {
                root.extend(name);
                At::Root
            }
            _ => At::Body,
        };
    }
    let named = |name: String| (!name.is_empty()).then_some(name);
    (named(own), named(root))
}

/// The folder question, when it is the whole screen.
///
/// The heading must be the first row with anything on it and the key row the last, with
/// two to four choices numbered from one directly above the key row, exactly one pointer
/// and the client's exact accepting label.
pub(crate) fn folder_question(lines: &[String]) -> Option<FolderReading> {
    let first = lines.iter().position(|l| !is_blank(l))?;
    let last = lines.iter().rposition(|l| !is_blank(l))?;
    if !eq_norm_words(lines[first].trim(), HEADING) || !is_folder_keys(lines[last].trim()) {
        return None;
    }
    let end = first + 1 + lines[first + 1..last].iter().rposition(|l| !is_blank(l))?;
    // One blank row at most separates the choices from the key row.
    if last - end > 2 {
        return None;
    }
    let mut start = end;
    while start > first + 1 && parse_choice(&lines[start - 1]).is_some() {
        start -= 1;
    }
    let choice_count = end + 1 - start;
    if !(2..=4).contains(&choice_count) {
        return None;
    }
    let (mut selected, mut accept) = (None, None);
    for (index, line) in lines[start..=end].iter().enumerate() {
        let choice = parse_choice(line)?;
        if choice.number.map(|n| n as usize) != Some(index + 1) {
            return None;
        }
        if choice.selected && selected.replace(index).is_some() {
            return None;
        }
        if eq_norm_words(choice.label, ACCEPT_LABEL) && accept.replace(index).is_some() {
            return None;
        }
    }
    let (own, root) = named_folders(&lines[first + 1..start]);
    Some(FolderReading {
        own,
        root,
        selected: selected?,
        accept: accept?,
        choice_count,
    })
}

/// What the bottom of a Codex screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The client refused the turn at its usage limit.
    UsageLimit,
    /// The client asks about lower credit usage without refusing a turn.
    RateLimitWarning,
    /// A turn is in progress.
    Working,
    /// An empty editor that takes a prompt.
    Idle,
    Unknown,
}

/// Rows searched upward from the screen's last row for the editor.
const EDITOR_REACH: usize = 48;
/// Rows the status block above the editor can take: its marker, its details, a tip and the
/// messages queued behind the turn.
const ACTIVITY_REACH: usize = 12;
/// Rows a wrapped usage-limit notice can take in a narrow terminal.
const NOTICE_ROWS: usize = 8;

const EFFORTS: [&str; 13] = [
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "default",
    "persistent",
    "auto",
    "standard",
    "extended",
];

/// `GPT-6.2-Astra high · ~/work`: the model and its effort, then whatever else the status
/// line is set to show. The client can draw model names in lower case and shows "default"
/// when no effort was chosen.
///
/// The reserve model has neither the GPT nor the Codex prefix. Require its full name.
fn model_footer(text: &str) -> bool {
    let Some((prefix, _)) = split_once_hint_sep(text) else {
        return false;
    };
    let Some((model, effort)) = prefix.trim().rsplit_once(char::is_whitespace) else {
        return false;
    };
    (starts_with_ci(model, "gpt-")
        || starts_with_ci(model, "codex")
        || model.eq_ignore_ascii_case("Luna Reserve"))
        && EFFORTS
            .iter()
            .any(|known| effort.eq_ignore_ascii_case(known))
}

/// `⚠ 2 warnings · f2 to view`: the warning counter, which can take a status row alone.
fn warning_footer(text: &str) -> bool {
    let Some((count, hint)) = text.strip_prefix("⚠ ").and_then(|t| t.split_once(' ')) else {
        return false;
    };
    !count.is_empty()
        && count.bytes().all(|b| b.is_ascii_digit())
        && (hint_eq_clauses(hint, &["warning", "f2 to view"])
            || hint_eq_clauses(hint, &["warnings", "f2 to view"])
            || hint
                .strip_prefix(is_hint_separator)
                .is_some_and(|key| eq_norm_words(key, "f2")))
}

/// Codex can add the cycle hint while idle or a clock during a turn.
fn mode_badge(text: &str) -> bool {
    let text = text.trim();
    if matches!(
        text,
        "Plan mode" | "Plan mode (⇧tab to cycle)" | "Plan mode (shift+tab to cycle)"
    ) {
        return true;
    }
    let text = text.strip_prefix("∞ ").unwrap_or(text).trim_start();
    let Some(rest) = text.strip_prefix("Persistent") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(clock) = rest.strip_prefix(" (").and_then(|c| c.strip_suffix(')')) else {
        return false;
    };
    !clock.is_empty()
        && clock.split(' ').all(|part| {
            part.strip_suffix(['h', 'm', 's']).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

/// Codex chooses the shortcuts on the left independently of the badge and
/// warning count on the right. Typing can remove any of the leading shortcuts.
/// Require the model above a lone side control or badge, since a continuation
/// of the draft can contain the same words while the footer is being drawn.
fn hint_footer(text: &str, after_model: bool) -> bool {
    // A plain mode badge can stand alone or sit just one space
    // after the left shortcuts. Verify the two sides separately.
    let plain = !text.contains('∞') && after_model;
    let keys = if plain && let Some(at) = text.find("Persistent").or_else(|| text.find("Plan mode"))
    {
        let (keys, badge) = text.split_at(at);
        if !badge_and_warnings(badge) {
            return false;
        }
        if keys.is_empty() {
            return true;
        }
        if !keys.ends_with(' ') {
            return false;
        }
        keys.trim_end()
    } else if let Some(at) = text.find(['∞', '⚠']) {
        let (left, status) = text.split_at(at);
        let badge = status.starts_with("∞ ");
        if !(warning_footer(status) || badge && badge_and_warnings(status)) {
            return false;
        }
        if left.is_empty() {
            return after_model || !badge;
        }
        let left = left.trim_end();
        left.strip_suffix(is_hint_separator).unwrap_or(left)
    } else {
        text
    };
    let mut clauses = keys.split(is_hint_separator);
    let first = clauses.next().unwrap_or_default();
    let standard = eq_norm_words(first, "← for agents") || eq_norm_words(first, "? for shortcuts");
    if !standard && !after_model {
        return eq_norm_words(text, "tab to queue message");
    }
    let shortcut = |clause: &str| {
        [
            "? for shortcuts",
            "⌃/ for side",
            "⌃/ to switch",
            "⌃c to archive",
        ]
        .iter()
        .any(|hint| eq_norm_words(clause, hint))
    };
    (standard || shortcut(first) || eq_norm_words(first, "tab to queue message"))
        && clauses.all(|clause| {
            shortcut(clause)
                || (after_model
                    && (eq_norm_words(clause, "Side from main thread")
                        || eq_norm_words(clause, "main failed")))
        })
}

/// With a draft in the editor Codex drops its shortcut hints, so the badge can stand
/// alone or followed only by the warning count: "Persistent (5s) · ⚠ 5 · f2".
fn badge_and_warnings(text: &str) -> bool {
    let Some((badge, _)) = text.split_once('⚠') else {
        return mode_badge(text);
    };
    let warning = &text[badge.len()..];
    badge
        .trim_end()
        .strip_suffix(is_hint_separator)
        .is_some_and(mode_badge)
        && (warning_footer(warning)
            || warning.strip_prefix("⚠ ").is_some_and(|n| {
                !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
            }))
}

/// A row the client draws under its editor that takes no answer.
fn status_footer(text: &str, after_model: bool) -> bool {
    model_footer(text)
        || hint_footer(text, after_model)
        || text.split_once('%').is_some_and(|(percent, suffix)| {
            !percent.is_empty()
                && percent.bytes().all(|c| c.is_ascii_digit())
                && eq_norm_words(suffix, "context left")
        })
}

/// Maximum continuation rows a wrapped model footer can take when it includes a session title.
const MAX_WRAPPED_TITLE_ROWS: usize = 4;

fn model_continuation_footer(line: &str) -> bool {
    hint_footer(strip_box_frame(line), true)
}

fn is_path_part(part: &str) -> bool {
    let whole = part.strip_suffix('/').unwrap_or(part);
    menu_option(part).is_none()
        && !is_dialog_hint(part)
        && whole
            .split('/')
            .all(|name| !matches!(name, "" | "." | ".."))
        && whole
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
}

/// How many rows under the model go on with the folder's path. Codex breaks it after a slash or a
/// hyphen, as often as it has to.
fn path_rows(below: &[String], model: usize) -> usize {
    let mut clauses = crate::rows::hint_clauses(strip_box_frame(&below[model]));
    let mut above = clauses.nth(1).unwrap_or_default();
    if !above.starts_with(['~', '/']) || clauses.next().is_some() {
        return 0;
    }
    let mut rows = 0;
    for line in &below[model + 1..] {
        let part = line.strip_prefix(INDENT).unwrap_or_default().trim_end();
        if !above.ends_with(['/', '-']) || !is_path_part(part) {
            break;
        }
        above = part;
        rows += 1;
    }
    rows
}

/// Whether the first token of `next_text` could not fit after `prev_line` within `width`.
fn wraps_at_margin(prev_line: &str, next_text: &str, width: usize) -> bool {
    let prev = prev_line.trim_end();
    let used = text_width(prev);
    if used > width {
        return false;
    }
    let mut words = next_text.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    let (gap, piece_width) = if prev.ends_with(['/', '-']) {
        (0, text_width(first))
    } else if first.chars().count() == 1 && first.chars().next().is_some_and(is_hint_separator) {
        // A separator (`·`) can wrap alone or together with the opening word of the title.
        let extra = words
            .next()
            .map_or(0, |word| 1usize.saturating_add(text_width(word)));
        (1, text_width(first).saturating_add(extra))
    } else {
        (1, text_width(first))
    };
    used.saturating_add(gap).saturating_add(piece_width) > width.saturating_sub(1)
}

fn check_title_row(
    text: &str,
    is_last_body: bool,
    split_badge: Option<&str>,
    ended_with_main_badge: &mut bool,
    ended_with_ellipsis: &mut bool,
) -> bool {
    if !is_last_body {
        return !text.contains(is_hint_separator);
    }
    if let Some(start) = split_badge {
        if let Some(prefix) = text.strip_suffix(start) {
            let valid = !prefix.trim().is_empty() && !prefix.contains(is_hint_separator);
            if valid {
                *ended_with_main_badge = true;
            }
            return valid;
        }
        return false;
    }
    if let Some(prefix) = text
        .strip_suffix(" · Main [default]")
        .or_else(|| text.strip_suffix(" · Main"))
    {
        let valid = !prefix.trim().is_empty() && !prefix.contains(is_hint_separator);
        if valid {
            *ended_with_main_badge = true;
        }
        return valid;
    }
    if text.contains(is_hint_separator) {
        return false;
    }
    if text.ends_with('…') {
        *ended_with_ellipsis = true;
    }
    true
}

/// Last row index of a valid wrapped model footer starting at `model`, if any.
fn wrapped_model_end(
    through_editor: &[String],
    below: &[String],
    model: usize,
    columns: Option<usize>,
) -> Option<usize> {
    if model == 0 {
        return None;
    }
    let ruled = is_decorative(&below[model - 1]);
    if !ruled && !is_blank(&below[model - 1]) {
        return None;
    }
    let end = (model + 1..below.len())
        .find(|&i| {
            let line = &below[i];
            is_blank(line) || is_decorative(line) || status_footer(strip_box_frame(line), true)
        })
        .unwrap_or(below.len());
    if end == model + 1 {
        return None;
    }
    let last = end - 1;
    let next = below.get(end);
    if next.is_some_and(|line| !model_continuation_footer(line)) {
        return None;
    }
    let cont = &below[model + 1..=last];

    if path_rows(below, model) == cont.len() {
        return Some(last);
    }
    if cont.len() > MAX_WRAPPED_TITLE_ROWS {
        return None;
    }
    // A side tab without the keyboard has a bare `›`. Codex never draws a menu there, so its name
    // can hold any words.
    if let Some((editor, above)) = through_editor.split_last()
        && editor.trim_end() == "›"
        && side_tab_status(above, &below[model..=last], columns)
    {
        return Some(last);
    }

    let anchored = ruled && next.is_some();
    let has_known_footer = next.is_some();
    let previous = below[model].trim_end();

    // Codex can break at either space in the badge or before its separator.
    // A badge with extra text is never a truncated title.
    if cont.len() == 1 {
        let title = cont[0].strip_prefix(INDENT)?.trim_end();
        if title.contains("[default]") {
            match title {
                "[default]" => return (anchored && previous.ends_with(" · Main")).then_some(last),
                "Main [default]" => return (anchored && previous.ends_with(" ·")).then_some(last),
                "· Main [default]" => {
                    return (anchored && !previous.ends_with(" ·")).then_some(last);
                }
                _ if !title.ends_with(" · Main [default]") => return None,
                _ => {}
            }
        }
    }

    // The start of the badge on the row above, when the last row holds only the rest of it.
    let last_text = below[last].strip_prefix(INDENT)?.trim_end();
    let split_badge = match last_text {
        "[default]" if anchored => Some(" · Main"),
        "Main [default]" if anchored => Some(" ·"),
        _ => None,
    };
    let body_cont = if split_badge.is_some() {
        &cont[..cont.len() - 1]
    } else {
        cont
    };
    for (idx, line) in body_cont.iter().enumerate() {
        let text = line.strip_prefix(INDENT)?.trim_end();
        let is_last_body = idx + 1 == body_cont.len();
        let bad_default = text.contains("[default]")
            && !(is_last_body
                && split_badge.is_none()
                && (text == "· Main [default]" || text.ends_with(" · Main [default]")));
        if text.is_empty()
            || bad_default
            || text.trim_start().starts_with(PROMPTS)
            || menu_option(text).is_some()
            || is_dialog_hint(text)
        {
            return None;
        }
    }

    if body_cont.len() == 1 && split_badge.is_none() {
        let text = body_cont[0].strip_prefix(INDENT)?.trim_end();
        if anchored && text.ends_with('…') {
            return Some(last);
        }
    }

    let model_row = strip_box_frame(&below[model]);
    let (_, after_model) = split_once_hint_sep(model_row)?;
    let after_model = after_model.trim();

    enum Phase<'a> {
        InPath(&'a str),
        NeedTitle,
        InTitle,
    }
    let mut phase = if let Some((path, rest)) = split_once_hint_sep(after_model) {
        let path = path.trim();
        let rest = rest.trim();
        if !path.starts_with(['~', '/']) {
            return None;
        }
        if rest.is_empty() {
            Phase::NeedTitle
        } else if rest.contains(is_hint_separator) || matches!(rest, "Main" | "Side" | "Agent") {
            return None;
        } else {
            Phase::InTitle
        }
    } else {
        if !after_model.starts_with(['~', '/']) {
            return None;
        }
        Phase::InPath(after_model)
    };

    let mut prev_line = previous;
    let mut all_breaks_wrapped = columns.is_some();
    let mut ended_with_main_badge = false;
    let mut ended_with_ellipsis = false;

    for (idx, line) in body_cont.iter().enumerate() {
        let is_last_body = idx + 1 == body_cont.len();
        let text = line.strip_prefix(INDENT)?.trim_end();
        match phase {
            Phase::InPath(prev_part) => {
                if let Some(after_sep) = text.strip_prefix(is_hint_separator) {
                    if let Some(width) = columns {
                        all_breaks_wrapped &= wraps_at_margin(prev_line, text, width);
                    }
                    let title = after_sep.trim_start();
                    if title.is_empty()
                        || !check_title_row(
                            title,
                            is_last_body,
                            split_badge,
                            &mut ended_with_main_badge,
                            &mut ended_with_ellipsis,
                        )
                    {
                        return None;
                    }
                    phase = Phase::InTitle;
                } else if let Some((path_cont, title_part)) = split_once_hint_sep(text) {
                    let path_cont = path_cont.trim_end();
                    let path_wraps = prev_part.ends_with(['/', '-'])
                        || columns.is_some_and(|w| {
                            let used = text_width(prev_line);
                            used <= w && used >= w.saturating_sub(1)
                        });
                    if !path_wraps || !is_path_part(path_cont) {
                        return None;
                    }
                    if let Some(width) = columns {
                        all_breaks_wrapped &= wraps_at_margin(prev_line, text, width);
                    }
                    let title = title_part.trim_start();
                    if title.is_empty() {
                        if is_last_body {
                            return None;
                        }
                        phase = Phase::NeedTitle;
                    } else {
                        if !check_title_row(
                            title,
                            is_last_body,
                            split_badge,
                            &mut ended_with_main_badge,
                            &mut ended_with_ellipsis,
                        ) {
                            return None;
                        }
                        phase = Phase::InTitle;
                    }
                } else if is_last_body {
                    // A tall draft can push the shortcuts off the screen.
                    // In their absence require rules around the editor.
                    let framed_draft = ruled
                        && model > 1
                        && through_editor.split_last().is_some_and(|(prompt, above)| {
                            !empty_prompt(prompt)
                                && above.last().is_some_and(|row| is_decorative(row))
                        });
                    return ((anchored || framed_draft)
                        && split_badge.is_none()
                        && prev_part.ends_with(['/', '-'])
                        && text.strip_suffix('…').is_some_and(is_path_part)
                        && all_breaks_wrapped
                        && columns.is_some_and(|w| wraps_at_margin(prev_line, text, w)))
                    .then_some(last);
                } else {
                    if !prev_part.ends_with(['/', '-']) || !is_path_part(text) {
                        return None;
                    }
                    if let Some(width) = columns {
                        all_breaks_wrapped &= wraps_at_margin(prev_line, text, width);
                    }
                    phase = Phase::InPath(text);
                }
            }
            Phase::NeedTitle | Phase::InTitle => {
                if let Some(width) = columns {
                    all_breaks_wrapped &= wraps_at_margin(prev_line, text, width);
                }
                let starts_main_badge = matches!(phase, Phase::InTitle)
                    && is_last_body
                    && split_badge.is_none()
                    && (text == "· Main" || text == "· Main [default]");
                if starts_main_badge {
                    if !(anchored || (columns.is_some() && all_breaks_wrapped)) {
                        return None;
                    }
                    ended_with_main_badge = true;
                } else if !check_title_row(
                    text,
                    is_last_body,
                    split_badge,
                    &mut ended_with_main_badge,
                    &mut ended_with_ellipsis,
                ) {
                    return None;
                }
                phase = Phase::InTitle;
            }
        }
        prev_line = line.trim_end();
    }

    if split_badge.is_some()
        && let Some(width) = columns
    {
        all_breaks_wrapped &= wraps_at_margin(prev_line, last_text, width);
    }

    if !matches!(phase, Phase::InTitle) {
        return None;
    }
    if ended_with_main_badge && (body_cont.len() == 1 || (columns.is_some() && all_breaks_wrapped))
    {
        return Some(last);
    }
    if anchored
        && ended_with_ellipsis
        && (body_cont.len() == 1 || (columns.is_some() && all_breaks_wrapped))
    {
        return Some(last);
    }
    if has_known_footer && columns.is_some() && all_breaks_wrapped {
        return Some(last);
    }
    None
}

/// A title or directory can wrap below the model even without the shortcut
/// row. An isolated badge or ellipsis needs the rule and shortcuts as well.
fn wrapped_model_footer(
    through_editor: &[String],
    below: &[String],
    index: usize,
    model_at: Option<usize>,
    columns: Option<usize>,
) -> bool {
    let Some(model) = model_at else { return false };
    index > model
        && wrapped_model_end(through_editor, below, model, columns)
            .is_some_and(|last| index <= last)
}

/// The editor at the bottom of a Codex screen.
struct Editor {
    row: usize,
    /// Last row of draft text, including any intervening blank rows.
    last_draft: usize,
    /// An empty prompt or the client's placeholder, with only status rows under it.
    empty: bool,
    /// The status rows under it include the model. The loading screen Codex paints before
    /// its folder question has the editor's shape and no model yet.
    model_footer: bool,
    /// Codex can finish a reply on Reserve and scroll the switch notice out of view.
    reserve: bool,
}

impl Editor {
    fn at_limit(&self, lines: &[String]) -> bool {
        self.reserve || limit_notice_above(lines, self.row)
    }
}

const PLACEHOLDERS: [&str; 3] = [
    "ask codex to do anything",
    "type a message or /command",
    "ask a follow-up question",
];

/// One of the client's placeholders for an empty editor.
///
/// A placeholder in other words reads as a draft: nothing but its dim ink, which this reader
/// doesn't look at, tells the two apart.
fn empty_prompt(prompt: &str) -> bool {
    let Some(rest) = prompt.strip_prefix(PROMPTS) else {
        return false;
    };
    let text = rest.trim();
    text.is_empty() || PLACEHOLDERS.iter().any(|hint| eq_norm_words(text, hint))
}

/// Whether the first row of a proposed reply would read as a choice or an
/// empty editor. Refuse it before typing rather than pressing Enter on a menu.
#[must_use]
pub fn codex_reply_ambiguous(text: &str) -> bool {
    let row = format!("› {text}");
    menu_option(&row).is_some() || empty_prompt(&row)
}

/// The editor: the lowest row that opens with the prompt mark in the first column, a draft's
/// further rows indented under it, then status rows and nothing else. A numbered or
/// yes-or-no row under the mark is a menu's choice, and no editor.
fn editor(lines: &[String]) -> Option<Editor> {
    editor_at_width(lines, None)
}

fn editor_at_width(lines: &[String], columns: Option<usize>) -> Option<Editor> {
    let input = prompt_at_width(lines, columns)?;
    menu_option(&lines[input.row]).is_none().then_some(input)
}

/// Read the layout without deciding whether the first row is a menu.
/// Only the question reader can use this boundary without that decision.
fn prompt_at_width(lines: &[String], columns: Option<usize>) -> Option<Editor> {
    let last = lines.iter().rposition(|l| !is_blank(l))?;
    let row = (last.saturating_sub(EDITOR_REACH)..=last)
        .rev()
        .find(|row| lines[*row].starts_with(PROMPTS))?;
    let (mut drafted, mut footer, mut model) = (false, false, false);
    let mut last_draft = row;
    let below = &lines[row + 1..=last];
    // The model anchors the footer. A line in the editor can itself look
    // like a model or a hint, including while the footer is being redrawn.
    let model_at = below
        .iter()
        .rposition(|line| model_footer(strip_box_frame(line)));
    for (i, line) in below.iter().enumerate() {
        if is_blank(line) || is_decorative(line) {
            continue;
        }
        let text = strip_box_frame(line);
        let separated = i > 0 && (is_blank(&below[i - 1]) || is_decorative(&below[i - 1]));
        if (footer || separated) && model_at.is_none_or(|at| i >= at) && status_footer(text, model)
        {
            footer = true;
            model |= model_footer(text);
        } else if model && wrapped_model_footer(&lines[..=row], below, i, model_at, columns) {
            continue;
        } else if footer || !line.starts_with(INDENT) {
            // Text after the status rows, or at the margin: something else is drawn here.
            return None;
        } else {
            drafted = true;
            last_draft = row + 1 + i;
        }
    }
    Some(Editor {
        row,
        last_draft,
        empty: !drafted && empty_prompt(&lines[row]),
        model_footer: model,
        reserve: model
            && model_at
                .is_some_and(|at| starts_with_ci(strip_box_frame(&below[at]), "Luna Reserve ")),
    })
}

/// A single Codex editor with an animated dot pattern above it. Only
/// adjacent Braille cells above the editor can change without changing
/// the result. A single spinning glyph keeps its original value.
/// The caller must separately check focus, admission, and the draft.
#[must_use]
pub fn codex_logo_frame(screen: &crate::VtScreen) -> Option<Vec<String>> {
    let dot = |ch: char| matches!(ch, '\u{2800}'..='\u{28ff}');
    if !screen.frame_complete()
        || !screen.drawn_since_resize()
        || !screen.grid().iter().flatten().any(|&ch| dot(ch))
    {
        return None;
    }
    let mut lines = screen.visible_lines();
    let columns = Some(screen.cols());
    let input = editor_at_width(&lines, columns)?;
    if !input.model_footer
        || split_side_panes_at_width(&lines, columns).is_some()
        || working_above(&lines, input.row)
        || input.at_limit(&lines)
        || pane_has_dialog_at_width(&lines, columns)
    {
        return None;
    }
    let mut found = false;
    for row in &mut lines[..input.row] {
        if !row.contains(dot) {
            continue;
        }
        let mut normalized = String::with_capacity(row.len());
        let mut previous = false;
        let mut cells = row.chars().peekable();
        while let Some(ch) = cells.next() {
            let run = dot(ch) && (previous || cells.peek().copied().is_some_and(dot));
            found |= run;
            normalized.push(if run { '\u{2800}' } else { ch });
            previous = dot(ch);
        }
        *row = normalized;
    }
    found.then_some(lines)
}

/// The editor holds a draft and no turn is in progress.
fn shows_draft_pane_at_width(lines: &[String], columns: Option<usize>) -> bool {
    folder_question(lines).is_none()
        && editor_at_width(lines, columns).is_some_and(|editor| {
            !editor.empty && !working_above(lines, editor.row) && !dialog_above(lines, editor.row)
        })
}

/// The editor is empty while a turn is in progress, with no dialog or limit notice open.
/// Checks `editor` and `working_above` first so idle frames short-circuit without allocating.
fn empty_working_pane(lines: &[String], columns: Option<usize>) -> bool {
    editor_at_width(lines, columns).is_some_and(|editor| {
        editor.empty
            && working_above(lines, editor.row)
            && !queued_btw_above(lines, editor.row)
            && !dialog_above(lines, editor.row)
            && !editor.at_limit(lines)
    }) && folder_question(lines).is_none()
        && !pane_has_dialog_at_width(lines, columns)
}

/// A draft in either pane protects the session from rotation. Only Main's
/// focused editor can be the destination of a prompt we typed.
pub(crate) fn draft_for_enter(lines: Vec<String>, width: usize) -> Option<(Vec<String>, usize)> {
    draft_for_enter_inner(lines, width, false)
}

/// Like [`draft_for_enter`], but also reads a draft typed into Main's focused
/// editor while a turn is in progress (for `/btw` side-chat or urgent delivery).
pub(crate) fn draft_for_enter_while_working(
    lines: Vec<String>,
    width: usize,
) -> Option<(Vec<String>, usize)> {
    draft_for_enter_inner(lines, width, true)
}

fn draft_for_enter_inner(
    lines: Vec<String>,
    width: usize,
    allow_working: bool,
) -> Option<(Vec<String>, usize)> {
    let (main, width) =
        if let Some((left, right, column)) = split_side_panes_at_width(&lines, Some(width)) {
            let right_cols = Some(width.saturating_sub(column + 1));
            let right_blocked = if allow_working {
                matches!(read_pane_at_width(&right, right_cols), Reading::UsageLimit)
            } else {
                matches!(
                    read_pane_at_width(&right, right_cols),
                    Reading::Working | Reading::UsageLimit
                )
            };
            if !main_holds_focus_at_width(&left, Some(column), &right, right_cols)
                || !editor_at_width(&right, right_cols).is_some_and(|editor| editor.empty)
                || right_blocked
                || pane_has_dialog_at_width(&right, right_cols)
            {
                return None;
            }
            (left, column)
        } else if full_screen_side_tab(&lines) {
            return None;
        } else {
            (lines, width)
        };
    let input = editor_at_width(&main, Some(width))?;
    if input.empty
        || folder_question(&main).is_some()
        || dialog_above(&main, input.row)
        || (!allow_working && working_above(&main, input.row))
        || (allow_working && input.at_limit(&main))
        || pane_has_dialog_at_width(&main, Some(width))
    {
        return None;
    }
    let body = main
        .into_iter()
        .take(input.last_draft + 1)
        .skip(input.row)
        .collect();
    Some((body, width))
}

/// What a single Codex editor shows after a menu choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexEditor {
    /// Even part of a placeholder looks like a draft before the model footer arrives.
    Drawing,
    Draft,
    Empty,
    EmptyAtLimit,
}

/// Read the editor independently of the turn status. A picker or a split
/// screen cannot confirm that a shortcut left a single empty editor.
#[must_use]
pub fn codex_editor(lines: &[String]) -> Option<CodexEditor> {
    codex_editor_at_width(lines, None)
}

/// Width-aware variant of [`codex_editor`].
#[must_use]
pub fn codex_editor_at_width(lines: &[String], columns: Option<usize>) -> Option<CodexEditor> {
    let input = editor_at_width(lines, columns)?;
    if full_screen_side_tab(lines)
        || split_side_panes_at_width(lines, columns).is_some()
        || pane_has_dialog_at_width(lines, columns)
    {
        return None;
    }
    Some(if !input.model_footer {
        // A clipped footer cannot confirm an empty editor. It need not
        // hide a visible key that cannot be part of a placeholder.
        let text = lines[input.row].strip_prefix(PROMPTS)?.trim();
        if input.empty || PLACEHOLDERS.iter().any(|hint| starts_with_ci(hint, text)) {
            CodexEditor::Drawing
        } else {
            CodexEditor::Draft
        }
    } else if !input.empty {
        CodexEditor::Draft
    } else if input.at_limit(lines) {
        CodexEditor::EmptyAtLimit
    } else {
        CodexEditor::Empty
    })
}

/// Whether Main's focused editor is empty while a turn is in progress and no dialog is open.
pub(crate) fn has_empty_working_composer(lines: &[String], columns: Option<usize>) -> bool {
    if let Some((left, right, width)) = split_side_panes_at_width(lines, columns) {
        let right_cols = columns.map(|c| c.saturating_sub(width + 1));
        return main_holds_focus_at_width(&left, Some(width), &right, right_cols)
            && editor_at_width(&right, right_cols).is_some_and(|editor| editor.empty)
            && !matches!(read_pane_at_width(&right, right_cols), Reading::UsageLimit)
            && !pane_has_dialog_at_width(&right, right_cols)
            && empty_working_pane(&left, Some(width));
    }
    empty_working_pane(lines, columns) && !full_screen_side_tab(lines)
}

/// Codex can display Session ID alone or next to the model. Only read the
/// complete footer directly under a ruled, empty working editor. A UUID
/// printed in a message, pasted into the editor or clipped is insufficient.
/// This extra layout never authorizes typing or pressing Enter.
#[must_use]
pub fn codex_working_session(lines: &[String]) -> Option<&str> {
    let row = lines.iter().rposition(|l| l.starts_with(PROMPTS))?;
    let [rule, status, rest @ ..] = &lines[row + 1..] else {
        return None;
    };
    let status = status.strip_prefix(INDENT)?.trim_end();
    let id = if model_footer(status) {
        split_once_hint_sep(status)?.1.trim_start()
    } else {
        status
    };
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        || !rule.starts_with("────────")
        || !is_decorative(rule)
        || row == 0
        || !is_decorative(&lines[row - 1])
        || !rest
            .iter()
            .all(|line| is_blank(line) || hint_footer(line.trim(), false))
        || split_side_panes(lines).is_some()
        || !empty_working_pane(&lines[..=row], None)
    {
        return None;
    }
    Some(id)
}

/// The editor holds a draft and no turn is in progress, across single-pane and side-pane layouts.
pub(crate) fn shows_draft(lines: &[String]) -> bool {
    shows_draft_at_width(lines, None)
}

/// Width-aware variant of [`shows_draft`].
pub(crate) fn shows_draft_at_width(lines: &[String], columns: Option<usize>) -> bool {
    if let Some((left, right, divider)) = split_side_panes_at_width(lines, columns) {
        let left_cols = Some(divider);
        let right_cols = columns.map(|c| c.saturating_sub(divider + 1));
        let (l_read, r_read) = (
            read_pane_at_width(&left, left_cols),
            read_pane_at_width(&right, right_cols),
        );
        let (l_draft, r_draft) = (
            shows_draft_pane_at_width(&left, left_cols),
            shows_draft_pane_at_width(&right, right_cols),
        );
        if l_read != Reading::Unknown || r_read != Reading::Unknown || l_draft || r_draft {
            return l_read != Reading::Working
                && r_read != Reading::Working
                && (l_draft || r_draft);
        }
    }
    shows_draft_pane_at_width(lines, columns)
}

/// `• Working (12s • esc to interrupt)`: the status row of a turn in progress, at the
/// margin.
fn working_marker(line: &str) -> bool {
    let status = line.split('│').next().unwrap_or_default().trim_end();
    status.starts_with(['•', '◦'])
        && (strip_suffix_norm(status, "esc to interrupt)").is_some()
            || clipped_interrupt(status)
            || split_once_norm(status, "esc to interrupt)").is_some_and(|(_, after)| {
                after
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(is_hint_separator)
            }))
}

/// Codex cuts the key hint at the pane edge when a step has a long name.
/// Require a timer and the beginning of the interrupt key hint together.
fn clipped_interrupt(status: &str) -> bool {
    let Some((step, hint)) = status
        .strip_suffix('…')
        .and_then(|s| s.rsplit_once(['•', '·']))
    else {
        return false;
    };
    let hint = hint.trim();
    hint.starts_with("esc to int")
        && "esc to interrupt)".starts_with(hint)
        && step.rsplit_once(" (").is_some_and(|(_, elapsed)| {
            !elapsed.trim().is_empty()
                && elapsed.split_whitespace().all(|part| {
                    part.strip_suffix(['h', 'm', 's'])
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
        })
}

/// Whether the block the client draws directly above its editor is a turn in progress. The
/// status row sits at the margin. Under it there are only its own indented rows (details, a
/// tip, queued messages) and the heading of a collapsed question. A finished turn, a later
/// message or a refusal under the marker makes it history.
fn working_above(lines: &[String], editor: usize) -> bool {
    lines[editor.saturating_sub(ACTIVITY_REACH)..editor]
        .iter()
        .rev()
        .find(|line| {
            !(is_blank(line)
                || is_decorative(line)
                || line.starts_with(' ')
                || eq_norm_words(line.trim(), "• Queued follow-up inputs"))
        })
        .is_some_and(|line| working_marker(line))
}

/// `  1 background terminal running · /ps to view · /stop to close`: Codex pins its live
/// background-terminal strip directly above the editor, below conversation history.
fn background_terminals_bar(line: &str) -> bool {
    let Some(rest) = line.strip_prefix(INDENT) else {
        return false;
    };
    if rest.starts_with(char::is_whitespace) {
        return false;
    }
    let Some((count, after)) = rest.split_once(' ') else {
        return false;
    };
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(after) = strip_prefix_ci(after, "background terminal") else {
        return false;
    };
    let after = strip_prefix_ci(after, "s").unwrap_or(after);
    let Some(after) = strip_prefix_ci(after, " running") else {
        return false;
    };
    let after = after.trim_start();
    let Some(sep) = after.chars().next().filter(|c| is_hint_separator(*c)) else {
        return false;
    };
    hint_eq_clauses(&after[sep.len_utf8()..], &["/ps to view", "/stop to close"])
}

/// Codex pins this meter above the editor, with room for the shortcut
/// only in wider panes. The meter is never itself a refusal.
fn quota_meter(line: &str) -> bool {
    let Some(text) = line
        .strip_prefix(INDENT)
        .map(|rest| rest.trim_matches(' '))
        .and_then(|rest| {
            rest.strip_prefix("⚠ weekly limit: ")
                .or_else(|| rest.strip_prefix("⚠ 5h limit: "))
        })
    else {
        return false;
    };
    let text = text.strip_suffix(" · /status").unwrap_or(text);
    let text = if let Some((left, reset)) = text.split_once(" · resets at ") {
        let Some((hour, minute)) = reset
            .strip_suffix(" AM")
            .or_else(|| reset.strip_suffix(" PM"))
            .and_then(|time| time.split_once(':'))
        else {
            return false;
        };
        if !matches!(hour.as_bytes(), [b'1'..=b'9'] | [b'1', b'0'..=b'2'])
            || !matches!(minute.as_bytes(), [b'0'..=b'5', b'0'..=b'9'])
        {
            return false;
        }
        left
    } else {
        text
    };
    // Codex changes “5% left” to “only 5% left” near the limit.
    let text = text.strip_prefix("only ").unwrap_or(text);
    let Some(percent) = text.strip_suffix("% left") else {
        return false;
    };
    matches!(
        percent.as_bytes(),
        [b'0'..=b'9'] | [b'1'..=b'9', b'0'..=b'9'] | b"100" | b"<1"
    )
}

/// The last non-status row above the editor or the suggestion.
fn history_bottom(lines: &[String], editor: usize) -> Option<usize> {
    let mut history = (0..editor).rev();
    let mut saw_meter = false;
    while let Some(row) = history.next() {
        let line = &lines[row];
        if is_blank(line) || is_decorative(line) || background_terminals_bar(line) {
            continue;
        }
        if !saw_meter && quota_meter(line) {
            saw_meter = true;
            continue;
        }
        // A wrapped strip must occupy two adjacent, indented rows.
        if row > 0 && line.starts_with(INDENT) {
            let first = &lines[row - 1];
            if first.starts_with(INDENT)
                && first.contains("background terminal")
                && first.len() + line.len() <= 192
                && background_terminals_bar(&format!("{} {}", first.trim_end(), line.trim_start()))
            {
                history.next();
                continue;
            }
        }
        return Some(row);
    }
    None
}

/// Whether the client still holds a message that begins with `start`. It shows those that it
/// sends later directly above its editor.
fn holds_above(lines: &[String], editor: usize, start: &str) -> bool {
    let Some(end) = history_bottom(lines, editor) else {
        return false;
    };
    let at_margin = |row: &String| !is_blank(row) && !row.starts_with(' ');
    let Some(head) = lines[..=end].iter().rposition(at_margin) else {
        return false;
    };
    ["• Queued follow-up inputs", "• Messages to be submitted "]
        .iter()
        .any(|name| lines[head].starts_with(name))
        && lines[head..=end].iter().any(|row| {
            let message = row.trim_start().strip_prefix("↳ ");
            message.is_some_and(|message| message.starts_with(start))
        })
}

/// Codex can queue Enter during startup. An empty composer beneath that
/// queue cannot confirm the side question or accept another delivery.
fn queued_btw_above(lines: &[String], editor: usize) -> bool {
    holds_above(lines, editor, "/btw ")
}

/// Whether the client still holds messages that the person sent.
#[must_use]
pub fn codex_holds_messages(lines: &[String]) -> bool {
    editor(lines).is_some_and(|editor| holds_above(lines, editor.row, ""))
}

struct Queue {
    editor: Editor,
    heading: usize,
    count: u32,
}

// Codex displays Shift+Left differently on macOS and Linux. Use
// the same two labels in the fast scan and the exact gutter check.
fn answer_gutter(row: &str) -> Option<usize> {
    let row = row.trim_end().strip_suffix(" to answer")?;
    let text = row.trim_start_matches(' ');
    matches!(text, "⇧←" | "shift+←").then_some(row.len() - text.len())
}

/// Require all three adjacent rows in their live position. A status update or
/// later turn below the shortcut puts the old queue back in history.
fn question_above(lines: &[String], editor: usize) -> Option<(usize, u32)> {
    let end = history_bottom(lines, editor)?;
    if end < 2 || lines[end - 2].trim_end() != "• Queued follow-up inputs" {
        return None;
    }
    // The bullet gutter can be two or three cells wide. The shortcut
    // belongs to the count immediately above it, one level deeper.
    let count_row = lines[end - 1].trim_end();
    let count_text = count_row.trim_start_matches(' ');
    let indent = count_row.len() - count_text.len();
    if !matches!(indent, 2 | 3) || answer_gutter(&lines[end]) != Some(indent + 2) {
        return None;
    }
    let (count, noun) = count_text.strip_prefix("? ")?.split_once(' ')?;
    if count.starts_with('0') || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count = count.parse::<u32>().ok()?;
    // Codex counts down the last seconds, then leaves the questions
    // open. A tick changes neither the count nor the offered action.
    let noun = if let Some((noun, timer)) = noun.split_once(" · ") {
        let seconds = timer.strip_suffix('s')?;
        if !matches!(
            seconds.as_bytes(),
            [b'1'..=b'9'] | [b'1'..=b'9', b'0'..=b'9']
        ) {
            return None;
        }
        noun
    } else {
        noun
    };
    let expected = if count == 1 { "question" } else { "questions" };
    if noun != expected {
        return None;
    }
    Some((end - 2, count))
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum QueuedQuestion {
    Idle,
    Working,
}

/// [queue.unsure] Up can recall a whole draft without a single typed
/// letter. Even a copy of the hint comes back in ordinary ink.
fn queue_editor_empty(lines: &[String], input: &Editor, screen: Option<&crate::VtScreen>) -> bool {
    let Some(screen) = screen else {
        return input.empty;
    };
    if !input.empty || input.row >= screen.rows() {
        return false;
    }
    if lines[input.row].trim_end_matches(' ').ends_with(PROMPTS) {
        return screen.cursor() == (input.row, 2);
    }
    screen.dim_from(input.row, 2)
}

/// The count, the rows just before the queue, and whether the shortcut is free.
pub(crate) fn queued_input<'a>(
    lines: &'a [String],
    screen: Option<&crate::VtScreen>,
) -> Option<(u32, &'a [String], bool)> {
    let Queue {
        count,
        heading,
        editor,
    } = queue(lines)?;
    let above = &lines[..heading];
    let rows = match above.iter().rposition(|row| !is_blank(row)) {
        Some(i) if working_marker(&above[i]) => &above[..i],
        _ => above,
    };
    Some((count, rows, queue_editor_empty(lines, &editor, screen)))
}

pub(crate) fn queued_question(lines: &[String]) -> Option<QueuedQuestion> {
    let queue = queue(lines)?;
    Some(if working_above(lines, queue.editor.row) {
        QueuedQuestion::Working
    } else {
        QueuedQuestion::Idle
    })
}

fn queue(lines: &[String]) -> Option<Queue> {
    if !lines
        .iter()
        .rev()
        .take(EDITOR_REACH + ACTIVITY_REACH)
        .any(|line| matches!(answer_gutter(line), Some(4 | 5)))
    {
        return None;
    }
    let editor = prompt_at_width(lines, None)?;
    let (heading, count) = question_above(lines, editor.row)?;
    // [queue.unsure] A recalled reply ("Yes, …") or a numbered list
    // looks like a menu. Require the model below it and no dialog keys
    // in the following rows. The draft still owns the keyboard.
    if menu_option(&lines[editor.row]).is_some()
        && (!editor.model_footer
            || lines[editor.row + 1..=editor.last_draft]
                .iter()
                .any(|row| is_dialog_hint(row)))
    {
        return None;
    }
    Some(Queue {
        editor,
        heading,
        count,
    })
}

/// `    ▸ Ran …` or `    ▸ N tool calls · Ran …`: Codex appends a collapsed command summary
/// indented four spaces when an in-flight command completes after the usage-limit refusal.
fn completed_command_summary(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("    ▸ ") else {
        return false;
    };
    let rest = rest.trim_end();
    let after_ran = if let Some(cmd) = rest.strip_prefix("Ran ") {
        Some(cmd)
    } else if let Some((count, tail)) = rest.split_once(" tool calls ") {
        let valid_count = !count.is_empty()
            && !count.starts_with('0')
            && count != "1"
            && count.bytes().all(|b| b.is_ascii_digit());
        valid_count
            .then_some(tail)
            .and_then(|t| {
                t.chars()
                    .next()
                    .filter(|c| is_hint_separator(*c))
                    .map(|c| &t[c.len_utf8()..])
            })
            .map(str::trim_start)
            .and_then(|t| t.strip_prefix("Ran "))
    } else {
        None
    };
    after_ran.is_some_and(|cmd| !cmd.trim().is_empty())
}

/// The service can put a complete banner under a refusal. A banner alone says
/// nothing about whether the last turn was refused.
fn service_banner_start(lines: &[String], bottom: usize) -> Option<usize> {
    if !lines[bottom].starts_with(INDENT) {
        return None;
    }
    let heading = (bottom.saturating_sub(12)..bottom)
        .rev()
        .find(|&row| lines[row].trim_end() == "  Usage limit reached")?;
    let body = &lines[heading + 1..=bottom];
    [
        "You can change models or request more usage.",
        "Your included usage is depleted. Choose an action to continue.",
        "Your included usage is exhausted. Choose an option below to continue.",
        concat!(
            "Your included usage is depleted. Choose an action to continue. ",
            "› 1. Open usage settings 2. View usage ",
            "Press a number to choose · esc to dismiss · type to continue"
        ),
        concat!(
            "Your included usage is exhausted. Choose an option below to continue. ",
            "› 1. Open usage settings 2. View usage ",
            "Press a number to choose · esc to dismiss · type to continue"
        ),
    ]
    .iter()
    .any(|expected| {
        eq_norm_words_iter(
            body.iter().flat_map(|line| line.split_whitespace()),
            expected,
        )
    })
    .then_some(heading)
}

/// Codex can announce the switch before it updates the footer. Require the
/// entire notice at the history margin, including its reason.
fn automatic_switch_start(lines: &[String], bottom: usize) -> Option<usize> {
    if !ends_with_ci(lines[bottom].trim_end(), "limits.") {
        return None;
    }
    let top = (bottom.saturating_sub(3)..=bottom)
        .rev()
        .find(|&row| lines[row].starts_with("• ") || lines[row].starts_with("■ "))?;
    let mut words = lines[top..=bottom]
        .iter()
        .flat_map(|row| row.split_whitespace())
        .skip(1);
    if !eq_norm_words_iter(words.by_ref().take(3), "Automatically switched to") {
        return None;
    }
    match words.next() {
        Some(model) if starts_with_ci(model, "gpt-") => {}
        Some("Luna") if words.next() == Some("Reserve") => {}
        _ => return None,
    }
    let mut words = words.peekable();
    let _ = words.next_if(|word| {
        EFFORTS
            .iter()
            .any(|effort| effort.eq_ignore_ascii_case(word))
    });
    eq_norm_words_iter(words, "due to usage limits.").then_some(top)
}

/// Whether the block directly above the editor is Codex's notice that the account hit its
/// usage limit: `■ You've hit your usage limit. …` from the first column, wrapped onto rows
/// that also start in the first column. Only blank rows, rules, the quota meter, a service
/// banner, summaries of commands that finished after the refusal, and the live background
/// terminal strip can sit between the notice and the editor.
///
/// That is the history fence. Codex appends to its history, so a newer message, a turn's
/// status or a finished turn's separator would sit between an old notice and the editor,
/// and a notice with any of them under it is conversation. Rows the client indents in
/// history (quoted output, a message's later rows) are never the notice and never part of it.
fn limit_notice_above(lines: &[String], editor: usize) -> bool {
    limit_notice_rows(lines, editor).is_some()
}

fn limit_notice_rows(lines: &[String], editor: usize) -> Option<std::ops::RangeInclusive<usize>> {
    let mut bottom = history_bottom(lines, editor)?;
    if let Some(heading) = service_banner_start(lines, bottom) {
        bottom = lines[..heading].iter().rposition(|line| !is_blank(line))?;
    }
    while completed_command_summary(&lines[bottom]) {
        bottom = bottom.checked_sub(1)?;
    }
    if let Some(top) = automatic_switch_start(lines, bottom) {
        return Some(top..=bottom);
    }
    let mut top = bottom;
    while !lines[top].starts_with("■ ") {
        let line = &lines[top];
        if top == 0
            || bottom - top + 1 >= NOTICE_ROWS
            || is_blank(line)
            || line.starts_with(char::is_whitespace)
            || line.starts_with(['›', '»', '•', '◦', '└', '⚠', '■', '─', '❯'])
        {
            return None;
        }
        top -= 1;
    }
    // A narrow terminal can break the notice inside its opening words.
    let shown = lines[top..=bottom]
        .iter()
        .flat_map(|line| line.chars().chain([' ']))
        .map(norm_char);
    let after_prefix = |prefix: &str| {
        let mut rest = shown.clone();
        prefix
            .chars()
            .filter(|c| !c.is_whitespace())
            .all(|c| rest.find(|c| !c.is_whitespace()) == Some(norm_char(c)))
            .then_some(rest)
    };
    if let Some(mut rest) = after_prefix("■ You've hit your usage limit") {
        // Keep "limits" out, but allow "limit for <model>".
        let matched = rest
            .find(|c| !c.is_whitespace())
            .is_none_or(|c| !c.is_alphanumeric())
            || after_prefix("■ You've hit your usage limit for").is_some_and(|mut model| {
                model.next().is_some_and(char::is_whitespace) && model.any(|c| !c.is_whitespace())
            });
        return matched.then_some(top..=bottom);
    }
    [
        "■ You're out of credits.",
        "■ You've reached your usage limit.",
        "■ Usage limit reached. You've reached your usage limit.",
        "■ Your workspace is out of credits.",
        "■ You hit your spend cap set in your workspace.",
        "■ You hit your spend cap set by the owner of your workspace.",
        "■ Quota exceeded. Check your plan and billing details.",
        "■ Your included usage is exhausted.",
    ]
    .iter()
    .any(|prefix| after_prefix(prefix).is_some())
    .then_some(top..=bottom)
}

/// Words a dialog's heading or choice uses. Codex can keep its editor on screen under a
/// modal, and numbered answers from the conversation can sit right above the editor, so a
/// numbered row holds the editor only next to wording like this.
const DIALOG_HEADINGS: [&str; 9] = [
    "usage limit reached",
    "approve command",
    "do you want to run this command",
    "would you like to run the following command",
    "allow this action",
    "do you want to proceed",
    "trust this",
    "do you trust",
    "quick safety check",
];
const DIALOG_LABELS: [&str; 8] = [
    "usage credits",
    "extra usage",
    "upgrade plan",
    "pay-as-you-go",
    "stop and wait",
    "allow once",
    "trust this folder",
    "deny this",
];

/// Whether a dialog's choices or key hint sit directly above the editor. Such an editor is
/// not ready for a prompt: the keyboard may belong to the dialog.
fn dialog_above(lines: &[String], editor: usize) -> bool {
    // A question alongside a running turn does not own the keyboard.
    if editor < lines.len()
        && question_above(lines, editor).is_some()
        && !working_above(lines, editor)
    {
        return true;
    }
    // The rows within reach of the editor, nearest first, rules not counted.
    let near = || {
        lines[..editor]
            .iter()
            .rev()
            .filter(|line| !is_decorative(line))
            .take(6)
    };
    // The recap's two choices own Enter even while the hints are
    // incomplete. A wrapped hint need not have indentation.
    let mut below = "";
    for line in lines[..editor]
        .iter()
        .rev()
        .filter(|line| !is_blank(line) && !is_decorative(line))
        .take(RECAP_HINT_ROWS + 2)
    {
        if line.trim_start().starts_with('•') {
            break;
        }
        if recap_choices(line, below).is_some() {
            return true;
        }
        below = line;
    }
    // Wrapped choices can push the pointer beyond six rows and the
    // heading off screen. Walk only the adjacent block of answers and
    // their indented continuations. Stop at the next conversation turn.
    for line in lines[..editor].iter().rev() {
        if is_blank(line) || is_decorative(line) {
            continue;
        }
        let row = strip_box_frame(line);
        if let Some(choice) = menu_option(row).filter(|choice| choice.digit.is_some()) {
            if row.starts_with(PROMPTS)
                || (starts_with_ci(choice.label, "Yes, ") && contains_ci(choice.label, "(y)"))
                || starts_with_ci(choice.label, "No, and tell Codex")
            {
                return true;
            }
        } else if row.starts_with(PROMPTS)
            || row.starts_with('•')
            || !(line.starts_with(char::is_whitespace) || line.starts_with(['│', '┃']))
        {
            break;
        }
    }
    let heading = near().any(|line| DIALOG_HEADINGS.iter().any(|h| contains_ci(line, h)));
    near().take(3).any(|line| {
        is_dialog_hint(line)
            || ((heading || DIALOG_LABELS.iter().any(|label| contains_ci(line, label)))
                && menu_option(strip_box_frame(line)).is_some())
    })
}

/// Read the entire Codex notice. The heading, explanation, and keys can
/// each wrap. A quoted notice has history above or an editor below it.
#[must_use]
pub fn codex_model_change_lines(lines: &[String]) -> bool {
    let rows = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    if !rows
        .clone()
        .next_back()
        .is_some_and(|last| ends_with_ci(last, "quit"))
    {
        return false;
    }
    // Allow the usual notice rows plus a heading and the key hints.
    let rows = rows.take(NOTICE_ROWS + 3).collect::<Vec<_>>();
    if !(3..=NOTICE_ROWS + 2).contains(&rows.len()) {
        return false;
    }
    let text = rows.join(" ");
    let Some((old, change)) = text.split_once(" is no longer available Codex now uses ") else {
        return false;
    };
    let Some((new, rest)) = change.split_once(" in place of ") else {
        return false;
    };
    !old.is_empty()
        && !new.is_empty()
        && rest
            .strip_prefix(old)
            .and_then(|s| s.strip_prefix(". Switch to "))
            .and_then(|s| s.strip_prefix(new))
            .and_then(|s| s.strip_prefix(" to continue. "))
            .is_some_and(|keys| hint_eq_clauses(keys, &["enter/esc continue", "⌃c quit"]))
}

/// Codex's yearly recap card, shown over a fresh client's editor at launch:
///
/// ```text
///   Your 2026 Codex Recap
/// › Watch now
///   Don’t ask again for 2026
///
///   ↑↓ choose · enter select · esc dismiss · type to continue
/// ```
///
/// The editor stays drawn beneath it, but Enter selects a choice instead of submitting
/// a typed prompt. Escape only closes the card. Match the whole card: one pointer, both
/// choices, the same year in heading and choice, and the client's own key row.
pub fn codex_recap_card_lines(lines: &[String]) -> bool {
    recap_rows(lines).is_some()
}

const RECAP_HINT_ROWS: usize = 4;

/// Year on the two choices and whether exactly one has the pointer.
fn recap_choices<'a>(watch: &str, skip: &'a str) -> Option<(&'a str, bool)> {
    fn pointed(row: &str) -> (bool, &str) {
        let row = row.trim();
        row.strip_prefix(POINTER.trim_end())
            .map_or((false, row), |rest| (true, rest.trim_start()))
    }
    let (skip_pointed, skip) = pointed(skip);
    let year = strip_prefix_norm(skip, "Don't ask again for ")?.trim();
    let (watch_pointed, watch) = pointed(watch);
    (eq_norm_words(watch, "Watch now")
        && year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit()))
    .then_some((year, skip_pointed != watch_pointed))
}

fn recap_rows(lines: &[String]) -> Option<std::ops::Range<usize>> {
    const KEYS: &str = "↑↓ choose · enter select · esc dismiss · type to continue";
    let keys = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("↑↓"))?;
    let mut rows = lines[..keys]
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, line)| !is_blank(line));
    let (_, skip) = rows.next()?;
    let (_, watch) = rows.next()?;
    let (year, pointed) = recap_choices(watch, skip)?;
    let (top, heading) = rows.next()?;
    let (asked, title) = strip_prefix_norm(heading.trim(), "Your ")?.split_once(' ')?;
    if !pointed || asked != year || !eq_norm_words(title, "Codex Recap") {
        return None;
    }
    // Narrow panes can split a clause or even a word. Match every
    // character of the four clauses over adjacent, nonempty rows.
    let count = (1..=RECAP_HINT_ROWS.min(lines.len() - keys))
        .take_while(|n| !is_blank(&lines[keys + n - 1]))
        .find(|n| crate::rows::eq_norm_hint_rows(&lines[keys..keys + n], KEYS))?;
    let end = keys + count;
    // [queue.first] A complete queue at the editor puts an earlier
    // recap in history. A quoted shortcut alone cannot displace a card.
    if queue(lines).is_some_and(|queue| queue.heading >= end) {
        return None;
    }
    Some(top..end)
}

/// For Escape only. Require the card immediately above the focused editor,
/// then check what remains for another question, a limit, or an active turn.
pub(crate) fn behind_recap(mut lines: Vec<String>, width: usize) -> Option<Vec<String>> {
    let card = recap_rows(&lines)?;
    let columns = Some(width);
    let input = editor_at_width(&lines, columns)?;
    if !input.model_footer
        || !lines
            .get(card.end..input.row)?
            .iter()
            .all(|line| is_blank(line) || is_decorative(line))
        || split_side_panes_at_width(&lines, columns).is_some()
        || full_screen_side_tab(&lines)
    {
        return None;
    }
    lines.drain(card);
    let editor = editor_at_width(&lines, columns)?;
    (!editor.at_limit(&lines)
        && !pane_has_dialog_at_width(&lines, columns)
        && !working_above(&lines, editor.row))
    .then_some(lines)
}

/// An approval can keep an unchanged editor visible underneath it. It can also
/// sit in the other pane, where the combined lines no longer match the form.
pub(crate) fn pane_has_dialog(lines: &[String]) -> bool {
    // A numbered draft under a verified queue is outside the dialog.
    let boundary = editor(lines)
        .map(|input| input.row)
        .or_else(|| queue(lines).map(|q| q.editor.row));
    pane_has_dialog_before(lines, None, boundary.unwrap_or(lines.len()))
}

fn pane_has_dialog_at_width(lines: &[String], columns: Option<usize>) -> bool {
    let boundary = editor_at_width(lines, columns).map_or(lines.len(), |e| e.row);
    pane_has_dialog_before(lines, columns, boundary)
}

fn pane_has_dialog_before(lines: &[String], columns: Option<usize>, boundary: usize) -> bool {
    codex_model_change_lines(lines)
        || codex_recap_card_lines(lines)
        || folder_question(lines).is_some()
        || dialog_above(lines, boundary)
        || crate::read_approval_request_lines(
            crate::ProviderKind::Codex,
            lines,
            columns.unwrap_or_else(|| lines.iter().map(|line| text_width(line)).max().unwrap_or(0)),
        )
        .is_some()
}

/// Whether a Codex prompt or approval owns the keyboard in either visible pane.
/// Test this independently of a draft or an unrecognised screen layout.
pub fn codex_dialog_visible(screen: &crate::VtScreen) -> bool {
    crate::client_dialog_lines(crate::ProviderKind::Codex, &screen.visible_lines()).is_some()
}

fn is_picker_footer(line: &str) -> bool {
    hint_eq_clauses(line, &["enter select", "esc back"])
}

const CREDITS_BANNER: &str = concat!(
    "You've reached your workspace credit limit ",
    "Your workspace is out of credits. Ask your workspace owner to add more. Notify owner?"
);
const USAGE_BANNER: &str = concat!(
    "Usage limit reached ",
    "Request a limit increase from your owner to continue using codex. Request increase?"
);
const ADVICE_HEADING: &str = "Approaching rate limits";

/// Whether `lines`, read bottom up, spell `expected` word for word, whatever the wrapping.
fn matches_wrapped_body<'a>(lines: impl Iterator<Item = &'a str>, expected: &str) -> bool {
    let mut words = expected.split_whitespace().rev().peekable();
    for line in lines {
        for word in line.split_whitespace().rev() {
            if !words.next().is_some_and(|want| eq_norm_str(word, want)) {
                return false;
            }
        }
        if words.peek().is_none() {
            return true;
        }
    }
    false
}

/// Enter buys credits here. Require the pointer at the left margin so a
/// quoted picker in an answer cannot stand in for this one.
fn reserve_picker(lines: &[String]) -> bool {
    let Some(end) = lines.iter().rposition(|row| !is_blank(row)) else {
        return false;
    };
    if !ends_with_ci(lines[end].trim_end(), "working") {
        return false;
    }
    let Some(heading) = (end.saturating_sub(16)..end)
        .rev()
        .find(|&row| strip_prefix_norm_words(&lines[row], "You're now using Luna,").is_some())
    else {
        return false;
    };
    let picker = &lines[heading..=end];
    picker.iter().any(|row| row.starts_with(POINTER))
        && eq_norm_words_iter(
            picker.iter().flat_map(|line| line.split_whitespace()),
            concat!(
                "You're now using Luna, a faster model for simpler tasks. ",
                "Add credits or upgrade to continue using the most advanced models. ",
                "› 1. Add credits 2. Upgrade 3. Continue with Luna Reserve ",
                "Press enter to confirm or esc to continue working"
            ),
        )
}

/// The picker Codex opens in place of its editor when a workspace member's request is
/// refused: the client's own banner, `1. Yes (y)` and `2. No (default) (n)` with one
/// pointer, and its key row as the last row on the screen.
fn workspace_limit_picker(lines: &[String]) -> bool {
    let mut bottom = lines.iter().rev().map(|line| line.trim());
    if !bottom
        .by_ref()
        .find(|line| !line.is_empty())
        .is_some_and(is_picker_footer)
    {
        return false;
    }
    let Some(no) = bottom.by_ref().find(|line| !line.is_empty()) else {
        return false;
    };
    let Some(yes) = bottom.next() else {
        return false;
    };
    let (yes_pointed, yes_label) = yes
        .strip_prefix(POINTER)
        .map_or((false, yes), |rest| (true, rest));
    let (no_pointed, no_label) = no
        .strip_prefix(POINTER)
        .map_or((false, no), |rest| (true, rest));
    if (yes_pointed == no_pointed)
        || !eq_norm_words(yes_label, "1. Yes (y)")
        || !eq_norm_words(no_label, "2. No (default) (n)")
    {
        return false;
    }
    let body = bottom
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .take(8);
    matches_wrapped_body(body.clone(), CREDITS_BANNER) || matches_wrapped_body(body, USAGE_BANNER)
}

/// A choice's own label, alone or followed by its description in a column of its own.
fn labelled(row: &str, label: &str) -> bool {
    strip_prefix_ci(row, label).is_some_and(|rest| rest.is_empty() || rest.starts_with("  "))
}

/// Escape dismisses this picker without changing the model. A limit
/// notice alone, a credit request or a picker in another pane is insufficient.
#[must_use]
pub fn codex_model_offer(lines: &[String]) -> bool {
    limit_advice(lines).is_some()
        && !full_screen_side_tab(lines)
        && split_side_panes(lines).is_none()
}

/// The model suggestion replaces the editor. Only an adjacent refusal means
/// the account is out of quota. The picker alone also blocks the next turn.
fn limit_advice(lines: &[String]) -> Option<Reading> {
    let bottom = lines.iter().rposition(|line| !is_blank(line))?;
    let footer = (bottom.saturating_sub(3)..=bottom)
        .rev()
        .find(|&at| crate::rows::eq_norm_hint_rows(&lines[at..=bottom], "enter select · esc back"));
    // A short terminal can end at the final choice. If there is room for
    // the key row, wait for it rather than acting on a partial repaint.
    if footer.is_none()
        && (bottom + 1 != lines.len() || !ends_with_ci(lines[bottom].trim_end(), "again)"))
    {
        return None;
    }
    let end = footer.unwrap_or(bottom + 1);
    // Narrow panes wrap any of the three choices, the heading or the keys.
    // Require one contiguous panel, the same offered model and one pointer.
    let (heading, body_at) = (end.saturating_sub(24)..end).rev().find_map(|at| {
        (at + 1..=end.min(at + 3))
            .find(|&after| {
                eq_norm_words_iter(
                    lines[at..after]
                        .iter()
                        .flat_map(|line| line.split_whitespace()),
                    ADVICE_HEADING,
                )
            })
            .map(|after| (at, after))
    })?;
    let body = &lines[body_at..end];
    let first_at = body.iter().position(|line| parse_choice(line).is_some())?;
    let (question, choices) = body.split_at(first_at);
    let mut selected = 0;
    let mut count = 0;
    let mut labels = [String::new(), String::new(), String::new()];
    for row in choices {
        if let Some(choice) = parse_choice(row) {
            let label = labels.get_mut(count)?;
            count += 1;
            if choice.number != u32::try_from(count).ok() {
                return None;
            }
            selected += usize::from(choice.selected);
            label.push_str(choice.label);
        } else if !is_blank(row) {
            if !row.starts_with(INDENT) || menu_option(row).is_some_and(|c| c.digit.is_some()) {
                return None;
            }
            let label = labels.get_mut(count.checked_sub(1)?)?;
            label.push(' ');
            label.push_str(row.trim());
        }
    }
    let offer = strip_prefix_norm(&labels[0], "Switch to ")?;
    let model = offer.split_whitespace().next()?;
    if selected != 1
        || !labelled(offer, model)
        || !labelled(&labels[1], "Keep current model")
        || !labelled(&labels[2], "Keep current model (never show again)")
        || !eq_norm_words(
            &question.join(" "),
            &format!("Switch to {model} for lower credit usage?"),
        )
    {
        return None;
    }
    Some(if limit_notice_above(lines, heading) {
        Reading::UsageLimit
    } else {
        Reading::RateLimitWarning
    })
}

/// Each `│` of `line`, with its place in the text and its column.
fn dividers(line: &str) -> impl Iterator<Item = (usize, usize)> {
    line.match_indices('│')
        .map(move |(at, _)| (at, text_width(&line[..at])))
}

/// Splits `line` at the `│` in column `col`, which is not its first one.
fn split_at_divider(line: &str, col: usize) -> Option<(&str, &str)> {
    if line.starts_with('│') {
        return None;
    }
    let (at, _) = dividers(line).find(|(_, column)| *column == col)?;
    let right = &line[at + '│'.len_utf8()..];
    Some((line[..at].trim_end(), right.trim_end()))
}

/// Shell output can remain above the tab bar with --no-alt-screen.
/// In a compact terminal the focused side tab replaces Main. A `›` before the buttons points to
/// more tabs.
fn side_tab_row(lines: &[String]) -> Option<usize> {
    lines.iter().rposition(|row| {
        row.trim()
            .rsplit_once('×')
            .is_some_and(|(title, controls)| {
                !title.is_empty()
                    && ["+ ›", "› + ›"]
                        .iter()
                        .any(|buttons| eq_norm_words(controls, buttons))
            })
    })
}

fn full_screen_side_tab(lines: &[String]) -> bool {
    side_tab_row(lines).is_some()
}

fn first_side_message(body: &[String]) -> Option<&[String]> {
    let start = body.iter().position(|row| !is_blank(row))?;
    let end = start + body[start..].iter().position(|row| is_blank(row))?;
    Some(&body[start..end])
}

/// Whether `rows` are the model, the folder, and the name of a side tab whose bar is in `above`.
///
/// Codex puts the same name on the tab and in this status row. Each ends in `…` where it runs out
/// of room, which in the status row can be before the name. Codex breaks the row at spaces,
/// slashes, and hyphens, and a long word anywhere, so compare the text without its gaps.
fn side_tab_status(above: &[String], rows: &[String], columns: Option<usize>) -> bool {
    let Some((tabs, _)) = side_tab_row(above).and_then(|bar| above[bar].rsplit_once('×')) else {
        return false;
    };
    let compact = |text: &str| text.split_whitespace().collect::<String>();
    let status = compact(&rows.join(" "));
    let shown = status.strip_suffix('…').unwrap_or(&status);
    let mut parts = shown.splitn(3, is_hint_separator).skip(1);
    let folder = parts.next().unwrap_or_default();
    let known = match parts.next().filter(|name| !name.is_empty()) {
        // A name can hold the sign too, but not between these blanks.
        Some(name) => tabs.split(" ×   ").any(|tab| {
            let label = compact(tab.trim_start_matches([' ', '‹']));
            let start = label.strip_suffix('…').unwrap_or(&label);
            !start.is_empty()
                && (start == name
                    || (start != label && name.starts_with(start))
                    || (shown != status && start.starts_with(name)))
        }),
        None => rows[1..].iter().all(|row| {
            let edge = |ch| matches!(ch, ' ' | '~' | '/' | '…') || is_hint_separator(ch);
            is_path_part(row.trim_matches(edge))
        }),
    };
    let wrapped = |width| {
        rows.windows(2)
            .all(|pair| wraps_at_margin(&pair[0], &pair[1], width))
    };
    known
        && folder.starts_with(['~', '/'])
        && rows[1..].iter().all(|row| row.starts_with(INDENT))
        && columns.is_none_or(wrapped)
}

/// The first submitted message in a focused side tab.
pub(crate) fn side_question(lines: Vec<String>) -> Option<Vec<String>> {
    Some(first_side_message(&focused_side_tab(lines)?)?.to_vec())
}

/// The rows between the tab bar and the empty editor of a side tab that has
/// the keyboard. On a narrow screen this tab fills the terminal. In a split,
/// both model rows can wrap while Main loses its placeholder, so use the tab
/// bar to locate the right pane.
pub(crate) fn focused_side_tab(mut lines: Vec<String>) -> Option<Vec<String>> {
    let top = side_tab_row(&lines)?;
    let last = lines.iter().rposition(|row| !is_blank(row))?;
    let side = &mut lines[top..=last];
    // A question can contain │ in its title. Require a divider on every
    // row, even when neither pane's wrapped status fits the editor parser.
    let divider = divider_columns(&side[0])
        .find(|&col| side.iter().all(|row| split_at_divider(row, col).is_some()));
    if let Some(col) = divider {
        for row in side.iter_mut() {
            *row = split_at_divider(row, col)?.1.to_owned();
        }
    }
    let input = side.iter().rposition(|row| row.starts_with(PROMPTS))?;
    if !eq_norm_words(
        side[input].strip_prefix(PROMPTS)?,
        "Ask a follow-up question",
    ) || !side[input + 1..].iter().any(|row| model_footer(row.trim()))
    {
        return None;
    }
    Some(side.get(1..input)?.to_vec())
}

fn divider_columns(row: &str) -> impl Iterator<Item = usize> {
    dividers(row)
        .map(|(_, column)| column)
        .filter(|column| *column >= 8)
}

/// Projects Codex's side-by-side agent split (`⌃/ for side`) into its left (Main) and right
/// (side thread) panes when a contiguous bottom-anchored `│` column divides at least the
/// bottom viewport (`>= 4` rows ending at `last`), including under `--no-alt-screen` where
/// earlier shell output sits above the inline TUI viewport.
pub(crate) fn split_side_panes(lines: &[String]) -> Option<(Vec<String>, Vec<String>, usize)> {
    split_side_panes_at_width(lines, None)
}

pub(crate) fn split_side_panes_at_width(
    lines: &[String],
    columns: Option<usize>,
) -> Option<(Vec<String>, Vec<String>, usize)> {
    const MIN_SPLIT_ROWS: usize = 4;
    let last = lines.iter().rposition(|l| !is_blank(l))?;
    if last + 1 < MIN_SPLIT_ROWS || lines[last].starts_with('│') {
        return None;
    }
    for col in divider_columns(&lines[last]) {
        let mut start = last + 1;
        while start > 0 && split_at_divider(&lines[start - 1], col).is_some() {
            start -= 1;
        }
        let span = last + 1 - start;
        if span < MIN_SPLIT_ROWS {
            continue;
        }
        let mut left = Vec::with_capacity(span);
        let mut right = Vec::with_capacity(span);
        for row in &lines[start..=last] {
            let (l, r) = split_at_divider(row, col)?;
            left.push(l.to_string());
            right.push(r.to_string());
        }
        let left_cols = Some(col);
        let right_cols = columns.map(|c| c.saturating_sub(col + 1));
        // At least one side must hold a Codex editor with its model footer (or a limit
        // picker/suggestion) so a table printed in a shell never masquerades as a split TUI.
        let has_codex_pane = main_lacks_the_keyboard(&left, col).is_some()
            || editor_at_width(&left, left_cols).is_some_and(|e| e.model_footer)
            || editor_at_width(&right, right_cols).is_some_and(|e| e.model_footer)
            || workspace_limit_picker(&left)
            || workspace_limit_picker(&right)
            || reserve_picker(&left)
            || reserve_picker(&right)
            || limit_advice(&left).is_some()
            || limit_advice(&right).is_some();
        if has_codex_pane {
            return Some((left, right, col));
        }
    }
    None
}

/// Whether Main (the left pane) positively holds keyboard focus rather than the side pane.
fn main_holds_focus_at_width(
    left: &[String],
    left_cols: Option<usize>,
    right: &[String],
    right_cols: Option<usize>,
) -> bool {
    let Some(l_ed) = editor_at_width(left, left_cols) else {
        return false;
    };
    let l_line = &left[l_ed.row];
    let r_line = editor_at_width(right, right_cols).map(|r_ed| right[r_ed.row].as_str());
    if l_line.starts_with('»') {
        return !r_line.is_some_and(|r| r.starts_with('»'));
    }
    // When neither pane uses `»`, require Main to show its full placeholder while the side
    // pane shows only an unfocused bare `›` mark.
    if r_line.is_some_and(|r| r.starts_with('»')) {
        return false;
    }
    let l_rest = l_line.strip_prefix(PROMPTS).unwrap_or("").trim();
    let r_rest = r_line
        .and_then(|r| r.strip_prefix(PROMPTS))
        .unwrap_or("")
        .trim();
    !l_rest.is_empty() && r_rest.is_empty()
}

/// Whether Codex drew this chat as the one without the keyboard: the mark, one more row, then the
/// status rows, which break at the edge, and no shortcuts. `Some(false)` when unsent text follows
/// the mark, and `None` for the placeholder or `»` of the chat that has the keyboard.
pub(crate) fn lacks_the_keyboard(lines: &[String], columns: usize) -> Option<bool> {
    let last = lines.iter().rposition(|row| !is_blank(row))?;
    let model = lines
        .iter()
        .rposition(|row| row.starts_with(INDENT) && model_footer(row.trim()))?;
    let (mark, below) = (&lines[model.checked_sub(2)?], &lines[model - 1]);
    let text = mark.strip_prefix('›')?;
    let whole = lines[model..=last]
        .windows(2)
        .all(|pair| wraps_at_margin(&pair[0], &pair[1], columns));
    if !whole || (!is_blank(text) && empty_prompt(mark)) {
        return None;
    }
    Some(is_blank(text) && is_blank(below))
}

/// The same for Main, whose status row ends in `Main [default]` while it has the keyboard. In a
/// row that is cut short that can be missing.
pub(crate) fn main_lacks_the_keyboard(lines: &[String], columns: usize) -> Option<bool> {
    let mut below = lines.iter().rev().take_while(|row| !row.starts_with('›'));
    let named = below.any(|row| row.ends_with('…') || row.ends_with("[default]"));
    lacks_the_keyboard(lines, columns).filter(|_| !named)
}

fn watch_heading(row: &str) -> bool {
    let row = row.trim_end();
    row == "Watch only" || row.ends_with(" · Watch only")
}

/// An agent that the person only watches can quote a request. Only the tabs come above its heading.
pub(crate) fn only_watched(lines: &[String]) -> bool {
    lines.iter().take(2).any(|row| watch_heading(row))
}

/// A box or a wide character in Main can interrupt the divider. The bottom part of the
/// split then leaves out the heading. Read the right edge above it without measuring Main.
pub(crate) fn watch_heading_above(lines: &[String], pane_rows: usize) -> bool {
    lines
        .iter()
        .rev()
        .skip_while(|row| is_blank(row))
        .skip(pane_rows)
        .any(|row| {
            row.rsplit_once('│')
                .is_some_and(|(_, right)| watch_heading(right))
        })
}

/// Reads the bottom of a single Codex pane.
fn read_pane_at_width(lines: &[String], columns: Option<usize>) -> Reading {
    // The folder question is a screen of its own. `CodexState` has no state for it.
    if folder_question(lines).is_some() {
        return Reading::Unknown;
    }
    if workspace_limit_picker(lines) || reserve_picker(lines) {
        return Reading::UsageLimit;
    }
    if let Some(advice) = limit_advice(lines) {
        return advice;
    }
    let Some(editor) = editor_at_width(lines, columns) else {
        return Reading::Unknown;
    };
    if working_above(lines, editor.row) {
        return Reading::Working;
    }
    if !editor.empty {
        // A move at a limit would discard what was typed.
        return Reading::Unknown;
    }
    if editor.at_limit(lines) {
        return Reading::UsageLimit;
    }
    if editor.model_footer
        && !dialog_above(lines, editor.row)
        && !queued_btw_above(lines, editor.row)
    {
        Reading::Idle
    } else {
        Reading::Unknown
    }
}

fn pane_has_non_history_limit(lines: &[String], columns: Option<usize>) -> bool {
    workspace_limit_picker(lines)
        || reserve_picker(lines)
        || limit_advice(lines).is_some()
        || editor_at_width(lines, columns).is_some_and(|editor| editor.reserve)
}

fn pane_limit_in_history(lines: &[String], columns: Option<usize>) -> bool {
    folder_question(lines).is_none()
        && !pane_has_non_history_limit(lines, columns)
        && editor_at_width(lines, columns).is_some_and(|editor| {
            editor.empty
                && !editor.reserve
                && !working_above(lines, editor.row)
                && limit_notice_above(lines, editor.row)
        })
}

/// Whether only the conversation above the empty editor says that the limit was reached. Codex
/// shows an old refusal again when it opens a conversation that stopped there.
#[must_use]
pub fn codex_limit_in_history(lines: &[String]) -> bool {
    codex_limit_in_history_at_width(lines, None)
}

/// The notice and its first cell in the visible grid, counting from zero.
#[derive(Debug, PartialEq, Eq)]
pub struct CodexLimitNotice {
    pub row: usize,
    pub column: usize,
    pub text: String,
}

/// The usage notice above each editor, even while it holds a draft. A caller
/// comparing notices across Enter must check the screen state separately.
#[must_use]
pub fn codex_limit_notices_at_width(
    lines: &[String],
    columns: usize,
) -> [Option<CodexLimitNotice>; 2] {
    let notice = |rows: &[String], width, top, column| {
        let editor = editor_at_width(rows, Some(width))?;
        let range = limit_notice_rows(rows, editor.row)?;
        Some(CodexLimitNotice {
            row: top + *range.start(),
            column,
            text: rows[range].join("\n"),
        })
    };
    if let Some((left, right, divider)) = split_side_panes_at_width(lines, Some(columns)) {
        // Both panes end at the last nonblank row. Shell output can precede them.
        let end = lines
            .iter()
            .rposition(|row| !is_blank(row))
            .map_or(0, |at| at + 1);
        let top = end.saturating_sub(left.len());
        [
            notice(&left, divider, top, 0),
            notice(
                &right,
                columns.saturating_sub(divider + 1),
                top,
                divider + 1,
            ),
        ]
    } else {
        [notice(lines, columns, 0, 0), None]
    }
}

/// Width-aware variant of [`codex_limit_in_history`].
#[must_use]
pub fn codex_limit_in_history_at_width(lines: &[String], columns: Option<usize>) -> bool {
    if let Some((left, right, divider)) = split_side_panes_at_width(lines, columns) {
        let left_cols = Some(divider);
        let right_cols = columns.map(|c| c.saturating_sub(divider + 1));
        let (l_read, r_read) = (
            read_pane_at_width(&left, left_cols),
            read_pane_at_width(&right, right_cols),
        );
        let (l_draft, r_draft) = (
            shows_draft_pane_at_width(&left, left_cols),
            shows_draft_pane_at_width(&right, right_cols),
        );
        if l_read == Reading::Working
            || r_read == Reading::Working
            || l_draft
            || r_draft
            || pane_has_non_history_limit(&left, left_cols)
            || pane_has_non_history_limit(&right, right_cols)
        {
            return false;
        }
        let l_hist = pane_limit_in_history(&left, left_cols);
        let r_hist = pane_limit_in_history(&right, right_cols);
        if !(l_hist || r_hist) {
            return false;
        }
        return !((!l_hist && pane_has_dialog_at_width(&left, left_cols))
            || (!r_hist && pane_has_dialog_at_width(&right, right_cols)));
    }
    pane_limit_in_history(lines, columns)
}

/// Reads the bottom of a Codex screen, whether single-pane or split with a side thread (`│`).
///
/// A usage limit can appear above an empty editor, above a model suggestion,
/// in the workspace picker, or when Codex switches to its reserve model.
/// In a side-by-side split, both panes share the same
/// harness and quota: a turn in progress or a typed draft in either pane takes precedence,
/// and otherwise a usage-limit refusal in either pane reports `UsageLimit`. An idle screen
/// requires Main to be idle and focused so automated input never lands in the side pane.
pub(crate) fn read_at_width(lines: &[String], columns: Option<usize>) -> Reading {
    if let Some((left, right, divider)) = split_side_panes_at_width(lines, columns) {
        let left_cols = Some(divider);
        let right_cols = columns.map(|c| c.saturating_sub(divider + 1));
        let (l_read, r_read) = (
            read_pane_at_width(&left, left_cols),
            read_pane_at_width(&right, right_cols),
        );
        let (l_draft, r_draft) = (
            shows_draft_pane_at_width(&left, left_cols),
            shows_draft_pane_at_width(&right, right_cols),
        );
        if l_read != Reading::Unknown || r_read != Reading::Unknown || l_draft || r_draft {
            if l_read == Reading::Working || r_read == Reading::Working {
                return Reading::Working;
            }
            if l_draft || r_draft {
                return Reading::Unknown;
            }
            let limit = |r| matches!(r, Reading::UsageLimit | Reading::RateLimitWarning);
            if limit(l_read) || limit(r_read) {
                if (!limit(l_read) && pane_has_dialog_at_width(&left, left_cols))
                    || (!limit(r_read) && pane_has_dialog_at_width(&right, right_cols))
                {
                    return Reading::Unknown;
                }
                return if [l_read, r_read].contains(&Reading::UsageLimit) {
                    Reading::UsageLimit
                } else {
                    Reading::RateLimitWarning
                };
            }
            if l_read == Reading::Idle
                && main_holds_focus_at_width(&left, left_cols, &right, right_cols)
                && (r_read == Reading::Idle
                    || editor_at_width(&right, right_cols)
                        .is_some_and(|e| e.empty && !dialog_above(&right, e.row)))
            {
                return Reading::Idle;
            }
            return Reading::Unknown;
        }
    }
    match read_pane_at_width(lines, columns) {
        Reading::Idle if full_screen_side_tab(lines) => Reading::Unknown,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[String]) -> Reading {
        read_at_width(lines, None)
    }

    #[test]
    fn codex_model_change_only_owns_the_keyboard_as_a_complete_dialog() {
        let heading = "GPT-7 Mini is no longer available";
        let body = "Codex now uses GPT-8 in place of GPT-7 Mini. Switch to GPT-8 to continue.";
        let keys = "enter/esc continue · ⌃c quit";
        let notice = format!("  {heading}\r\n\r\n  {body}\r\n  {keys}");
        let dialog = |text: &str| {
            let mut screen = crate::VtScreen::new(16, 100, 0);
            screen.feed(text.as_bytes());
            codex_dialog_visible(&screen)
        };
        assert!(dialog(&notice));
        let narrow = "  GPT-7 Mini is no longer\r\n  available\r\n\r\n  Codex now uses GPT-8 in\r\n  place of GPT-7 Mini. Switch\r\n  to GPT-8 to continue.\r\n  enter/esc continue · ⌃c\r\n  quit";
        let mut screen = crate::VtScreen::new(16, 30, 0);
        screen.feed(narrow.as_bytes());
        assert!(codex_dialog_visible(&screen));
        assert!(!dialog(&narrow.replace("available", "")));
        assert!(!dialog(&narrow.replace("quit", "")));
        assert!(dialog(&notice.replace("Switch to", "\r\n  Switch to")));
        for other in [
            format!("{heading}\r\n{body}"),
            format!("• The client says\r\n{notice}"),
            format!("{notice}\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-8 high · ~"),
            notice.replace("Switch to GPT-8", "Switch to GPT-9"),
            notice.replace("GPT-7 Mini.", "GPT-8."),
            notice.replace(keys, "enter to send"),
        ] {
            assert!(!dialog(&other), "{other}");
        }
    }

    #[test]
    fn codex_reply_avoids_choice_rows_and_the_clients_own_placeholders() {
        for text in [
            "Yes, keep  both résumé files.",
            "No",
            "deny",
            "1. One",
            "[2] Two",
            "Ask Codex to do anything",
        ] {
            assert!(codex_reply_ambiguous(text), "{text}");
        }
        for text in [
            "Keep  both résumé files.",
            "Yesterday",
            "Now",
            "Please allow time.",
        ] {
            assert!(!codex_reply_ambiguous(text), "{text}");
        }
    }

    const BACK: &str = "  2. Back to Agent Command Center";
    const NOTE: [&str; 2] = [
        "  Note: This folder is inside a Git project. The answer is saved for the",
        "  repository root:",
    ];

    fn screen(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    /// Codex 0.179 at launch on a fresh login, with a handoff prompt already typed beneath.
    const RECAP_CARD: &str = "\
  >_ OpenAI Codex (v0.179.0)
     ~/project

  Local  ⌃x b cycle

  Your 2026 Codex Recap

› Watch now
  Don’t ask again for 2026

  ↑↓ choose · enter select · esc dismiss · type to continue

──────────────────────────────────────────────────────────────────
› You are continuing an active coding session in `/work/project`
  after Vapor switched this session to another harness.
──────────────────────────────────────────────────────────────────
  GPT-6.3-Astra persistent · ~/project";

    #[test]
    fn the_recap_card_owns_the_keyboard_over_a_typed_editor() {
        let shown = lines(RECAP_CARD);
        assert!(codex_recap_card_lines(&shown));
        assert!(pane_has_dialog(&shown));
        // The pointer can sit on either choice.
        let moved = RECAP_CARD
            .replace("› Watch now", "  Watch now")
            .replace("  Don’t ask again for 2026", "› Don’t ask again for 2026");
        assert!(codex_recap_card_lines(&lines(&moved)));
    }

    #[test]
    fn a_recap_card_needs_its_heading_choices_and_keys() {
        for (from, to) in [
            ("esc dismiss", "esc back"),
            ("Your 2026 Codex Recap", "Your 2025 Codex Recap"),
            ("Your 2026 Codex Recap", "Codex Recap"),
            ("› Watch now", "  Watch now"),
            (
                "  Don’t ask again for 2026",
                "› Don’t ask again for 2026\n› Watch now",
            ),
            ("Watch now", "Watch later"),
        ] {
            let changed = RECAP_CARD.replacen(from, to, 1);
            assert!(!codex_recap_card_lines(&lines(&changed)), "{from} -> {to}");
        }
    }

    fn accept_row(prefix: &str) -> String {
        format!("{prefix}{ACCEPT_LABEL}")
    }

    /// The roomy layout: blank rows around the names, the body and the choices.
    fn question(named: &[&str], choices: &[&str]) -> Vec<String> {
        let heading = format!("  {HEADING}");
        let body = format!("  {QUESTION_PREFIX} Codex can read, edit, and run files here.");
        let keys = "  enter continue · esc back";
        let mut rows = vec!["", heading.as_str()];
        rows.extend_from_slice(named);
        rows.extend_from_slice(&[
            "",
            body.as_str(),
            "  Continue only if these files are yours.",
            "",
        ]);
        rows.extend_from_slice(choices);
        rows.extend_from_slice(&["", keys, "", ""]);
        screen(&rows)
    }

    /// A terminal with few rows: no blank row anywhere.
    fn compact(named: &[&str], choices: &[&str]) -> Vec<String> {
        question(named, choices)
            .into_iter()
            .filter(|row| !row.is_empty())
            .collect()
    }

    /// (own, root, selected, accept, choice count)
    type Read = (Option<String>, Option<String>, usize, usize, usize);

    fn folder(rows: &[String]) -> Option<Read> {
        folder_question(rows).map(|q| (q.own, q.root, q.selected, q.accept, q.choice_count))
    }

    #[test]
    fn the_question_is_read_from_a_screen_of_its_own() {
        let accept = accept_row("› 1. ");
        let found = folder(&question(&["  /work/app"], &[&accept, BACK])).unwrap();
        assert_eq!(found, (Some("/work/app".into()), None, 0, 0, 2));

        let moved = folder(&question(
            &["  /work/app"],
            &[&accept_row("  1. "), "› 2. Back to Agent Command Center"],
        ))
        .unwrap();
        assert_eq!((moved.2, moved.3), (1, 0));

        let small = folder(&compact(&["  /work/app"], &[&accept, BACK])).unwrap();
        assert_eq!(small, found);
    }

    /// Codex 0.180.0 draws the Control key as `⌃` on a Mac and as `^` on Linux.
    #[test]
    fn the_control_key_reads_the_same_on_a_mac_and_on_linux() {
        for control in ["⌃", "^"] {
            let accept = accept_row("› 1. ");
            let mut rows = question(&["  /work/app"], &[&accept, BACK]);
            let keys = rows.iter().rposition(|row| !row.is_empty()).unwrap();
            rows[keys] = format!("  enter continue · esc back · {control}c quit");
            assert!(folder(&rows).is_some(), "{rows:?}");

            let notice = format!(
                "  GPT-7 Mini is no longer available\r\n\r\n  \
                 Codex now uses GPT-8 in place of GPT-7 Mini. Switch to GPT-8 to continue.\r\n  \
                 enter/esc continue · {control}c quit"
            );
            let mut screen = crate::VtScreen::new(16, 100, 0);
            screen.feed(notice.as_bytes());
            assert!(codex_dialog_visible(&screen), "{notice}");

            for keys in ["/ for side", "/ to switch", "c to archive"] {
                let row = format!("← for agents · ? for shortcuts · {control}{keys}");
                assert!(hint_footer(&row, false), "{row}");
            }
        }
    }

    #[test]
    fn the_repository_a_folder_belongs_to_is_named_beside_it() {
        let accept = accept_row("› 1. ");
        let named = ["  /work/app/pkg", "", NOTE[0], NOTE[1], "  /work/app"];
        for rows in [
            question(&named, &[&accept, BACK]),
            compact(&named, &[&accept, BACK]),
        ] {
            let found = folder(&rows).unwrap();
            assert_eq!(found.0.as_deref(), Some("/work/app/pkg"));
            assert_eq!(found.1.as_deref(), Some("/work/app"));
        }

        // Long names wrap wherever the row ends, inside a word or on a space. A name is
        // read without its whitespace.
        let wrapped = [
            "  /work/a long na",
            "  me/app/pk",
            "  g",
            NOTE[0],
            NOTE[1],
            "  /work/a long",
            "  name/app",
        ];
        for rows in [
            question(&wrapped, &[&accept, BACK]),
            compact(&wrapped, &[&accept, BACK]),
        ] {
            let found = folder(&rows).unwrap();
            assert_eq!(found.0.as_deref(), Some("/work/alongname/app/pkg"));
            assert_eq!(found.1.as_deref(), Some("/work/alongname/app"));
        }
    }

    #[test]
    fn a_short_terminal_shortens_one_name_and_drops_the_other() {
        let accept = accept_row("› 1. ");
        let named = [NOTE[0], NOTE[1], "  /Volumes/work/…/checkouts/app"];
        let found = folder(&compact(&named, &[&accept, BACK])).unwrap();
        assert_eq!(found.0, None);
        assert_eq!(found.1.as_deref(), Some("/Volumes/work/…/checkouts/app"));

        // Nothing is named at all: the choices are read, and nothing claims to know the
        // folder.
        let bare = folder(&compact(&[], &[&accept, BACK])).unwrap();
        assert_eq!((bare.0, bare.1), (None, None));
        // Text this crate does not know under the heading names no folder either.
        let other = folder(&question(
            &["  Shared folder", "  /work/app"],
            &[&accept, BACK],
        ))
        .unwrap();
        assert_eq!((other.0, other.1), (None, None));
    }

    #[test]
    fn rows_that_only_resemble_the_choices_are_not_a_question() {
        let accept = accept_row("› 1. ");
        let plain = accept_row("  1. ");
        for choices in [
            // No pointer, and two of them.
            vec![plain.as_str(), BACK],
            vec![accept.as_str(), "› 2. Back to Agent Command Center"],
            // One choice, and five.
            vec![accept.as_str()],
            vec![accept.as_str(), BACK, "  3. More", "  4. More", "  5. More"],
            // Numbers that do not count up from one.
            vec![BACK, accept.as_str()],
            vec![accept.as_str(), "  3. Back to Agent Command Center"],
            // A mark that is not in the first column, or not set off from the number.
            vec![accept_row(" › 1. ").as_str(), BACK],
            vec![accept_row("›1. ").as_str(), BACK],
            vec![accept_row("› 1.  ").as_str(), BACK],
            // Another accepting label, none, and two.
            vec![format!("{accept} for every folder").as_str(), BACK],
            vec!["› 1. Continue", BACK],
            vec![accept.as_str(), "  2. Back", &accept_row("  3. ")],
            // A gap inside the choices.
            vec![accept.as_str(), "", BACK],
        ] {
            let rows = question(&["  /work/app"], &choices);
            assert_eq!(folder(&rows), None, "{choices:?}");
        }
        assert_eq!(folder(&[]), None);
        assert_eq!(folder(&screen(&["", ""])), None);
        assert_eq!(folder(&screen(&["  Folder access"])), None);
    }

    #[test]
    fn the_question_has_to_be_the_whole_screen() {
        let accept = accept_row("› 1. ");
        let live = question(&["  /work/app"], &[&accept, BACK]);
        assert!(folder(&live).is_some());
        // `CodexState` has no state for the question, and it is never an idle editor.
        assert_eq!(read(&live), Reading::Unknown);

        // Quoted in a conversation: the editor and its footer are below.
        let mut quoted = live.clone();
        quoted.truncate(quoted.len() - 2);
        quoted.extend(screen(&[
            "",
            "› Ask Codex to do anything",
            "",
            "  gpt-5 default · /work/app",
        ]));
        assert_eq!(folder(&quoted), None);

        // Printed by a shell: its prompt is below.
        let mut printed = live.clone();
        printed.truncate(printed.len() - 2);
        printed.push("me@host app %".into());
        assert_eq!(folder(&printed), None);

        // Anything above the heading is another screen.
        let mut under_banner = screen(&[">_ OpenAI Codex (v0.169.0)", ""]);
        under_banner.extend(live.clone());
        assert_eq!(folder(&under_banner), None);

        // The key row ends it. Without that row the choices are not being asked.
        let keys = live.iter().rposition(|row| !row.is_empty()).unwrap();
        let mut unfinished = live.clone();
        unfinished.truncate(keys);
        assert_eq!(folder(&unfinished), None);
        for hint in [
            "  enter continue",
            "  enter continue · esc back · ⌃c",
            "  enter continue · esc back · ⌃c quit · tab more",
        ] {
            let mut reworded = live.clone();
            reworded[keys] = hint.into();
            assert_eq!(folder(&reworded), None);
        }
        let mut distant = live.clone();
        distant.splice(keys..keys, screen(&["", ""]));
        assert_eq!(folder(&distant), None);

        let mut renamed = live;
        renamed[1] = "  Folder settings".into();
        assert_eq!(folder(&renamed), None);
    }

    /// The editor as Codex 0.174 draws it, between two rules.
    const RULED: &str = "────────────────────────────────────────\n› Ask Codex to do anything\n────────────────────────────────────────\n  GPT-6.2-Astra high · ~/work\n  ← for agents · ? for shortcuts            ⚠ 1 warning · f2 to view";
    /// The editor as Codex 0.169 draws it.
    const PLAIN: &str = "» Ask Codex to do anything\n\n  GPT-6.2-Astra ultra · ~ · Main [default]\n  ← for agents · ? for shortcuts";
    const NOTICE: &str = "■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase more credits or try again at Dec\n5th, 2026 3:13 PM.";

    fn above(rows: &str, editor: &str) -> Reading {
        read(&lines(&format!("{rows}\n\n{editor}")))
    }

    #[test]
    fn session_id_is_bound_to_a_clear_working_footer() {
        let id = "01a28404-f545-7761-bf65-e9c6d446bbd1";
        let editor = RULED.replace("GPT-6.2-Astra high · ~/work", id);
        let live = format!("• Working (2s • esc to interrupt)\n{editor}");
        assert_eq!(codex_working_session(&lines(&live)), Some(id));
        let with_model = live.replace(id, &format!("gpt-5.4 default · {id}"));
        assert_eq!(codex_working_session(&lines(&with_model)), Some(id));
        for blocked in [
            with_model.replace("default", "unknown"),
            format!("{id}\n{RULED}"),
            editor,
            live.replace("Ask Codex to do anything", id),
            live.replace(id, &id[..35]),
            format!("{live}\n  2. Allow"),
            format!("{live}\n  {id}"),
            live.replace("› Ask Codex to do anything", "› 1. Allow"),
        ] {
            assert_eq!(codex_working_session(&lines(&blocked)), None, "{blocked}");
        }
    }

    #[test]
    fn an_empty_editor_with_its_model_under_it_is_idle() {
        for editor in [RULED, PLAIN] {
            assert_eq!(read(&lines(editor)), Reading::Idle, "{editor}");
            assert_eq!(
                above("• All checks pass.\n\n─ Worked for 1m 02s ─────", editor),
                Reading::Idle
            );
            // A bare prompt mark is an empty editor too.
            let bare = editor.replace(" Ask Codex to do anything", "");
            assert_eq!(read(&lines(&bare)), Reading::Idle, "{bare}");
            // An answer that ends in a numbered list is conversation.
            assert_eq!(
                above(
                    "• Next steps:\n  1. Run the tests\n  2. Open the PR",
                    editor
                ),
                Reading::Idle
            );
        }
        // The loading screen Codex paints before its folder question shows no model yet.
        let loading = "  >_ OpenAI Codex (v0.174.0)\n     loading\n\n────────────\n› Ask Codex to do anything\n────────────\n  ? for shortcuts";
        assert_eq!(read(&lines(loading)), Reading::Unknown);
        // A draft, on one row or several, is neither idle nor working.
        for draft in [
            "› fix the build\n\n  GPT-6.2-Astra high · ~",
            "› first line\n  second line\n\n  GPT-6.2-Astra high · ~",
            "› Explain this codebase\n\n  GPT-6.2-Astra high · ~",
        ] {
            assert_eq!(read(&lines(draft)), Reading::Unknown, "{draft}");
        }
        // Something else drawn under the editor.
        for under in [
            "› Ask Codex to do anything\n\n  GPT-6.2-Astra high · ~\nme@host %",
            "› Ask Codex to do anything\nNew activity · enter/esc latest · ? shortcuts",
            "› 1. Yes\n  2. No\n\n  GPT-6.2-Astra high · ~",
        ] {
            assert_eq!(read(&lines(under)), Reading::Unknown, "{under}");
        }
        assert_eq!(read(&[]), Reading::Unknown);
        assert_eq!(read(&lines("$ ls\na b c\n$")), Reading::Unknown);
    }

    #[test]
    fn a_turn_in_progress_is_the_status_row_directly_above_the_editor() {
        for editor in [RULED, PLAIN] {
            for status in [
                "• Working (12s • esc to interrupt)",
                "◦ Working (2s • esc to interrupt)",
                "• Compacting context (54s • esc to interrupt)",
                "• Working (3m • esc to interrupt)\n  └ Tip: Use /mcp to list configured MCP tools.",
                "• Working (1h 38m 22s • esc to interrupt)\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer",
                "• Working (9s • esc to interrupt) · 1 background terminal running",
                "• Verifying the final build (2h 27m 47s • esc to interrup…\n  └ Tip: Use /hooks",
                "◦ Running a command (12s · esc to int…",
            ] {
                assert_eq!(above(status, editor), Reading::Working, "{status}");
            }
            // A draft typed during the turn does not hide it.
            let drafting = editor.replace("Ask Codex to do anything", "and then run the tests");
            assert_eq!(
                above("• Working (12s • esc to interrupt)", &drafting),
                Reading::Working
            );
            for history in [
                // The turn finished, or a later row closed it.
                "• Working (12s • esc to interrupt)\n─ Worked for 3m ─",
                "• Working (12s • esc to interrupt)\n■ Conversation interrupted",
                "• Working (12s • esc to interrupt)\n› and another thing",
                // Quoted inside a message or a draft, it is indented.
                "• The status row read:\n  • Working (9s • esc to interrupt)",
                "• Worked (12s)",
                "• Working on it",
                "• The text read esc to interrup…",
                "• Working (12s • esc to inspect…",
                "• Working (3s • esc to interrup…\n─ Worked for 3m ─",
            ] {
                assert_ne!(above(history, editor), Reading::Working, "{history}");
            }
        }
        assert_eq!(
            read(&lines(
                "› draft\n  • Working (9s • esc to interrupt)\n\n  GPT-6.2-Astra high · ~"
            )),
            Reading::Unknown
        );
    }

    #[test]
    fn a_refusal_confirms_an_empty_editor_only_after_the_footer_arrives() {
        for editor in [RULED, PLAIN] {
            let screen = format!("{NOTICE}\n{editor}");
            assert!(!codex_model_offer(&lines(&screen)));
            assert_eq!(
                codex_editor(&lines(&screen)),
                Some(CodexEditor::EmptyAtLimit)
            );
            assert_eq!(
                codex_editor(&lines(&screen.replace("Ask Codex to do anything", "y"))),
                Some(CodexEditor::Draft)
            );
            assert_eq!(codex_editor(&lines(editor)), Some(CodexEditor::Empty));
        }
        assert_eq!(
            codex_editor(&lines(&format!("{NOTICE}\n› Ask Codex to do anything"))),
            Some(CodexEditor::Drawing)
        );
        assert_eq!(codex_editor(&lines("› Ask Co")), Some(CodexEditor::Drawing));
        assert_eq!(codex_editor(&lines("› y")), Some(CodexEditor::Draft));
    }

    #[test]
    fn the_usage_limit_notice_counts_only_directly_above_an_empty_editor() {
        for editor in [RULED, PLAIN] {
            for notice in [
                NOTICE,
                "■ You've hit your usage limit. Try again at 3:13 PM.",
                "■ You’ve hit your usage limit.",
                // A narrow terminal breaks the notice anywhere.
                "■ You've hit your usage\nlimit. Visit https://chatgpt.com/settings/usage\nto purchase more credits.",
                "■ You’ve hit y\nour usage limi\nt.",
            ] {
                assert_eq!(above(notice, editor), Reading::UsageLimit, "{notice}");
                // Older history above the notice changes nothing.
                assert_eq!(
                    above(
                        &format!("› go on\n\n• Working (3s • esc to interrupt)\n\n{notice}"),
                        editor
                    ),
                    Reading::UsageLimit
                );
            }
            // Background terminals stay pinned between history and the editor, so a limit
            // notice directly above that status bar is still the latest refusal.
            for status_bar in [
                "  1 background terminal running · /ps to view · /stop to close",
                "  2 background terminals running · /ps to view · /stop to close",
            ] {
                let rows = format!("{NOTICE}\n\n{status_bar}");
                assert_eq!(above(&rows, editor), Reading::UsageLimit, "{status_bar}");
            }
            // In-flight commands can finish after Codex prints its usage-limit refusal and
            // append a collapsed command summary directly under the notice.
            for summary in [
                "    ▸ Ran set -e; cargo test -p vapor-vt",
                "    ▸ Ran 2 commands",
                "    ▸ 15 tool calls · Ran set -eu; umask 077",
                "    ▸ Ran first\n    ▸ Ran second",
            ] {
                let rows = format!("{NOTICE}\n{summary}");
                assert_eq!(above(&rows, editor), Reading::UsageLimit, "{summary}");
            }
            // A later turn or non-summary indented row still fences off the notice.
            for fenced in [
                format!("{NOTICE}\n› continue\n    ▸ Ran 2 commands"),
                format!("{NOTICE}\n• Done.\n    ▸ Ran 2 commands"),
                format!("{NOTICE}\n  ▸ Ran 2 commands"),
                format!("{NOTICE}\n    ▸ 1 tool calls · Ran echo hi"),
                format!("{NOTICE}\n    ▸ Ran "),
            ] {
                assert_ne!(above(&fenced, editor), Reading::UsageLimit, "{fenced}");
            }
            // The history fence: anything the client drew after the notice makes it
            // conversation.
            for after in [
                "› try again",
                "• Working (2s • esc to interrupt)",
                "─ Worked for 3m ─",
                "• Done. The limit message above is old.",
                "  2 background jobs finished earlier",
                "⚠ Heads up, you have less than 5% of your weekly limit left.",
            ] {
                let rows = format!("{NOTICE}\n\n{after}");
                assert_ne!(above(&rows, editor), Reading::UsageLimit, "{after}");
            }
            // The same words anywhere else are conversation.
            for quoted in [
                "› Print ‘■ You’ve hit your usage limit’ in a fixture",
                "• The CLI printed: ■ You've hit your usage limit.",
                "• It printed:\n  ■ You've hit your usage limit. Try again later.",
                "■ You've hit your build timeout.",
                "■ You've hit your usage limits before, so plan ahead.",
                "You've hit your usage limit.",
                "■ Conversation interrupted - tell the model what to do differently.",
            ] {
                assert_ne!(above(quoted, editor), Reading::UsageLimit, "{quoted}");
            }
            // A draft keeps the screen unknown: a move would discard it.
            let drafting = editor.replace("Ask Codex to do anything", "one more thing");
            assert_eq!(above(NOTICE, &drafting), Reading::Unknown);
        }
        // Without the editor nothing says the notice is the last thing drawn.
        assert_eq!(read(&lines(NOTICE)), Reading::Unknown);
    }

    /// The other refusals of Codex 0.179 at a used-up allowance: one model's own limit, a
    /// workspace without credits, and a spend cap.
    #[test]
    fn every_refusal_at_a_used_up_allowance_is_a_usage_limit() {
        for editor in [RULED, PLAIN] {
            let draft = editor.replace("Ask Codex to do anything", "keep this");
            for notice in [
                "■ You’ve hit your usage limit for GPT-6.3-Astra. Switch to another model now, or try again at 3:13 PM.",
                "■ You're out of credits. Your workspace is out of credits. Add credits to continue using Codex.",
                "■ Usage limit reached. You've reached your usage limit. Increase your limits to continue using codex.",
                "■ Your workspace is out of credits. Ask your workspace owner to refill in order to continue.",
                "■ You hit your spend cap set by the owner of your workspace. Ask an owner to increase your spend cap to continue.",
                "■ You hit your spend cap set in your workspace. Increase your spend cap to continue.",
                "■ Your workspace is out of credits. Add credits to continue.",
                "■ Quota exceeded. Check your plan and billing details.",
                "■ Your included usage is exhausted. Choose an option below to continue.",
                "■ You’re out of credits.",
                "■ Automatically switched to Luna Reserve due to usage limits.",
                "■ You've reached your usage limit.",
                "■ You’ve hit your usage lim\nit for GPT-6.3-Astra. Switch to another model now.",
                "■ Your workspace is out of cre\ndits. Add credits to continue.",
            ] {
                assert_eq!(above(notice, editor), Reading::UsageLimit, "{notice}");
                assert_eq!(above(notice, &draft), Reading::Unknown);
            }
            for other in [
                "• The client said:\n  ■ You're out of credits.",
                "• Ran echo\n  └ ■ Quota exceeded. Check your plan and billing details.",
                "■ You’ve hit your usage limit forever.",
                "■ Your workspace is out of credits soon.",
                "■ Quota exceeded. Check the disk.",
            ] {
                assert_ne!(above(other, editor), Reading::UsageLimit, "{other}");
            }
        }
    }

    /// The service can put a banner of its own between the refusal and the editor, with or
    /// without choices (snapshots of Codex 0.179).
    #[test]
    fn a_service_banner_under_the_refusal_does_not_hide_it() {
        for banner in [
            "  Usage limit reached\n  Your included usage is depleted.\n  Choose an action to continue.\n\n› 1. Open usage settings\n  2. View usage\n\n  Press a number to choose · esc to dismiss · type to continue",
            "  Usage limit reached\n  You can change models or request more usage.",
        ] {
            for editor in [RULED, PLAIN] {
                let shown = format!("{NOTICE}\n\n{banner}");
                assert_eq!(above(&shown, editor), Reading::UsageLimit, "{shown}");
                let draft = editor.replace("Ask Codex to do anything", "keep this");
                assert_eq!(above(&shown, &draft), Reading::Unknown);
                assert_ne!(above(banner, editor), Reading::UsageLimit);
                for stale in [
                    format!("{NOTICE}\n• Done.\n{banner}"),
                    format!("{shown}\n› go on"),
                    shown.replace("Usage limit reached", "Usage limit warning"),
                ] {
                    assert_ne!(above(&stale, editor), Reading::UsageLimit, "{stale}");
                }
            }
        }
    }

    /// The footer on the client's reserve model, whose name has no "gpt-" in it.
    #[test]
    fn an_empty_editor_on_the_reserve_model_holds_no_draft() {
        for editor in [
            RULED.replace("GPT-6.2-Astra high", "Luna Reserve default"),
            PLAIN.replace("GPT-6.2-Astra ultra", "Luna Reserve default"),
        ] {
            let rows = lines(&editor);
            assert!(!shows_draft(&rows), "{editor}");
            assert_eq!(read(&rows), Reading::UsageLimit, "{editor}");
            assert_eq!(codex_editor(&rows), Some(CodexEditor::EmptyAtLimit));
            assert_eq!(
                above("• The tests are updated.", &editor),
                Reading::UsageLimit
            );
            let draft = editor.replace("Ask Codex to do anything", "keep this");
            assert!(shows_draft(&lines(&draft)));
            assert_eq!(read(&lines(&draft)), Reading::Unknown);
        }
    }

    /// The meter names its reset when it has one, as recorded with Codex 0.179.0.
    #[test]
    fn a_meter_that_names_its_reset_is_a_meter() {
        let meter = "                      ⚠ 5h limit: 7% left · resets at 3:21 PM · /status";
        assert!(quota_meter(meter));
        assert_eq!(above(meter, RULED), Reading::Idle);
        for invalid in ["3:21", "13:21 PM", "3:61 PM", "3:21 PM later"] {
            assert!(!quota_meter(&meter.replace("3:21 PM", invalid)));
        }
        let shown = format!("{NOTICE}\n\n{meter}");
        assert_eq!(above(&shown, RULED), Reading::UsageLimit);
    }

    /// At a used-up allowance Codex 0.179 goes on with a weaker model by itself, after the
    /// refusal or without one. The row in the history is worded as in its source, and the
    /// picker is a snapshot of its own tests. The picker's first choice buys credits.
    #[test]
    fn the_clients_own_step_down_is_a_usage_limit() {
        const PICKER: &str = "  You’re now using Luna, a faster model for simpler tasks.\n  Add credits or upgrade to continue using the most advanced models.\n\n\n› 1. Add credits\n  2. Upgrade\n  3. Continue with Luna Reserve\n\n  Press enter to confirm or esc to continue working";
        let switched = "• Automatically switched to Luna Reserve medium due to usage limits.";
        let editor = PLAIN.replace("GPT-6.2-Astra ultra", "Luna Reserve medium");
        assert_ne!(editor, PLAIN);
        for bottom in [PICKER, &editor, PLAIN] {
            for history in [switched.to_string(), format!("{NOTICE}\n\n{switched}")] {
                assert_eq!(above(&history, bottom), Reading::UsageLimit, "{history}");
            }
        }
        for other in [
            format!("• Example:\n  {switched}"),
            format!("• Ran echo\n  └ {switched}"),
            format!("{switched}\n\n› continue"),
            format!("{switched}\n• Done."),
            switched.replace("medium", "unknown"),
            switched.replace("usage limits.", "a preference."),
        ] {
            assert_ne!(above(&other, PLAIN), Reading::UsageLimit, "{other}");
        }
        let wrapped = switched.replace(" medium", "\n  medium");
        assert_eq!(above(&wrapped, PLAIN), Reading::UsageLimit);
        assert_eq!(
            above(&switched.replace(" medium", ""), PLAIN),
            Reading::UsageLimit
        );
        assert_eq!(
            above(&switched.replace("Luna Reserve", "GPT-6-Luna"), PLAIN),
            Reading::UsageLimit
        );
        // Additional usage on Reserve counts even after the switch row scrolls away.
        assert_eq!(above("• Additional usage", &editor), Reading::UsageLimit);
        assert_eq!(above("• Additional usage", PLAIN), Reading::Idle);
        assert_eq!(
            above("• Done.", &PLAIN.replace('~', "Luna Reserve medium")),
            Reading::Idle
        );
        assert_eq!(
            above(switched, &editor.replace("medium", "high")),
            Reading::UsageLimit
        );
        assert_eq!(
            above(
                &format!("{switched}\n• Working (3s • esc to interrupt)"),
                &editor
            ),
            Reading::Working
        );
        let draft = editor.replace("Ask Codex to do anything", "keep this");
        assert_eq!(above(switched, &draft), Reading::Unknown);
        assert_eq!(
            codex_editor(&lines(&format!("{switched}\n\n{editor}"))),
            Some(CodexEditor::EmptyAtLimit)
        );
        let picker = lines(PICKER);
        assert!(crate::offers_paid_usage_lines(&picker));
        assert!(!codex_model_offer(&picker));
        assert_eq!(codex_editor(&picker), None);
        assert_eq!(read(&picker), Reading::UsageLimit);
        assert_ne!(
            above(switched, &PICKER.replace("› ", "  › ")),
            Reading::UsageLimit
        );
        assert_ne!(
            above(switched, &PICKER.replace("› ", "  ")),
            Reading::UsageLimit
        );
        let back = "• Automatically switched back to GPT-6.2-Astra ultra because ordinary usage is available again.";
        assert_eq!(above(back, PLAIN), Reading::Idle);
    }

    #[test]
    fn only_a_pinned_weekly_meter_can_sit_between_the_refusal_and_editor() {
        for editor in [RULED, PLAIN] {
            for meter in [
                "                                    ⚠ weekly limit: 0% left · /status",
                "                                          ⚠ weekly limit: 8% left",
                "                  ⚠ weekly limit: 11% left · /status",
                "                            ⚠ weekly limit: only 5% left",
                "                            ⚠ weekly limit: only 0% left · /status",
                "                   ⚠ weekly limit: <1% left · /status",
                "                   ⚠ 5h limit: only <1% left",
                "                   ⚠ 5h limit: 0% left · /status",
            ] {
                let shown = format!("{NOTICE}\n\n{meter}");
                assert_eq!(above(&shown, editor), Reading::UsageLimit, "{shown}");
                assert_eq!(above(meter, editor), Reading::Idle);
                let draft = editor.replace("Ask Codex to do anything", "my draft");
                assert_eq!(above(&shown, &draft), Reading::Unknown);
                let working = format!("{NOTICE}\n• Working (9s • esc to interrupt)\n{meter}");
                assert_eq!(above(&working, editor), Reading::Working);
                for newer in [
                    "• All done.",
                    "  ? 1 question",
                    "› another request",
                    "  Queued follow-up inputs",
                    "  ⚠ weekly limit: 8% left · /status extra",
                ] {
                    let rows = format!("{NOTICE}\n\n{newer}\n{meter}");
                    assert_ne!(above(&rows, editor), Reading::UsageLimit, "{rows}");
                }
            }
            for text in [
                "⚠ weekly limit: 0% left",
                "  ⚠ weekly limit: -1% left",
                "   ⚠ weekly limit: 001% left",
                "   ⚠ weekly limit: 101% left",
                "   ⚠ weekly limit: 8% left · /reset",
                "   ⚠ weekly limit: 8% left · /status now",
                "   ⚠ weekly limit: 8% left to use",
                "   ⚠ weekly limit: only 01% left",
                "   ⚠ weekly limit: only 5% left today",
                "   ⚠ 5h limit: <2% left",
                "   ⚠ 5h limit: only <1% left · /reset",
                "   ⚠ 5h limit: 12.5% left",
                "   ⚠ 6h limit: 0% left",
            ] {
                let shown = format!("{NOTICE}\n\n{text}");
                assert_ne!(above(&shown, editor), Reading::UsageLimit, "{shown}");
            }
        }
    }

    #[test]
    fn a_wrapped_background_bar_is_status_only_when_complete() {
        let bar = "  2 background terminals running · /ps to view\n  · /stop to close";
        for valid in [
            bar.to_owned(),
            bar.replace("view\n  ·", "view ·\n  "),
            bar.replace("running · /ps to view\n  ·", "running\n  · /ps to view ·"),
        ] {
            let shown = format!("{NOTICE}\n\n{valid}");
            assert_eq!(above(&shown, PLAIN), Reading::UsageLimit, "{shown}");
            assert_eq!(above(&valid, PLAIN), Reading::Idle);
            assert_eq!(above(&format!("{shown}\n• Done"), PLAIN), Reading::Idle);
        }
        for bad in [
            bar.replace("/ps", "/edit"),
            bar.replace("/stop", "/quit"),
            bar.replace("\n  ·", "\n·"),
            bar.replace("\n  ·", "\n  › draft\n  ·"),
            bar.replace("2 background", "many background"),
            format!("{bar} pending"),
        ] {
            assert_ne!(
                above(&format!("{NOTICE}\n{bad}"), PLAIN),
                Reading::UsageLimit,
                "{bad}"
            );
        }
    }

    #[test]
    fn a_dialog_above_the_echoed_draft_owns_the_keyboard() {
        let lines = [
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            "› Resume the guide check",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo",
        ]
        .map(str::to_owned);
        assert_eq!(read(&lines), Reading::Unknown);
        assert!(!shows_draft(&lines), "an approval is not an editable draft");
    }

    #[test]
    fn a_command_question_blocks_the_echo_even_without_a_key_hint() {
        let rows = [
            "Do you want to run this command?",
            "  $ cargo test",
            "› 1. Yes, proceed",
            "  2. No, change the plan",
            "› Resume the guide check",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo",
        ];
        for question in [rows[0], "Would you like to run the following command?"] {
            let mut data = screen(&rows);
            data[0] = question.to_owned();
            assert!(pane_has_dialog(&data));
            assert!(!shows_draft(&data));
            assert_eq!(read(&data), Reading::Unknown);
        }
    }

    #[test]
    fn selected_answers_cover_the_editor_even_when_the_heading_is_clipped() {
        let limited = [
            "■ You’ve hit your usage limit. Try again at 3:13 PM.",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo",
        ];
        assert_eq!(read(&screen(&limited)), Reading::UsageLimit);
        for heading in [
            "Would you like to run the following command?",
            "Would you like to make the following edits?",
            "Would you like to grant these permissions?",
            "Would you like to send input to this process?",
            "Do you want to approve network access to \"demo.invalid\"?",
            "",
        ] {
            for choices in [
                [
                    "› 1. Yes, proceed (y)",
                    "  2. No, and tell Codex what to do differently (esc)",
                ],
                ["  1. Yes, just this once", "› 2. No"],
                ["› 1. Yes, grant these permissions for this turn", "  2. No"],
                ["│ 1. Yes, proceed (y) │", "│ › 2. No │"],
            ] {
                let mut rows = vec![
                    heading,
                    "  $ cargo test",
                    "  --workspace",
                    "  --lib",
                    "  --locked",
                    "  --offline",
                ];
                rows.extend(choices);
                rows.extend([
                    "",
                    "› Resume from the selected handoff",
                    "",
                    "  GPT-6.2-Astra ultra · ~/src/demo",
                ]);
                let pane = screen(&rows);
                assert!(pane_has_dialog(&pane), "{rows:?}");
                assert!(!shows_draft(&pane));
                let split = join_side_by_side(&limited, &rows, 72);
                assert_eq!(read(&split), Reading::Unknown);
                assert!(!shows_draft(&split));
            }
        }
        let history = lines(
            "1. Start the build\n2. Run tests\n› Resume from the selected handoff\n\n  GPT-6.2-Astra ultra · ~/src/demo",
        );
        assert!(shows_draft(&history));
        assert!(!pane_has_dialog(&history));
    }

    #[test]
    fn a_wrapped_choice_above_the_echo_keeps_the_keyboard() {
        for rows in [
            "› 1. Yes, proceed (y)\n  2. Yes, and don't ask again\n     for commands that start\n     with this folder and\n     other arguments (p)\n  3. No, and tell Codex what\n     to do differently (esc)",
            "  1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)",
        ] {
            let draft = lines(&format!(
                "{rows}\n› Resume the guide check\n\n  GPT-6.2-Astra ultra · ~/src/demo"
            ));
            assert!(pane_has_dialog(&draft), "{rows}");
            assert!(!shows_draft(&draft));
            let idle = lines(&format!("{rows}\n{PLAIN}"));
            assert_eq!(read(&idle), Reading::Unknown);
        }
        for history in [
            "1. Yes, proceed\n2. No, leave it there",
            "› 1. Yes, proceed (y)\n  2. No\n• Finished checking the guide.",
        ] {
            let rows = lines(&format!(
                "{history}\n› Resume the guide check\n\n  GPT-6.2-Astra ultra · ~/src/demo"
            ));
            assert!(shows_draft(&rows), "{history}");
            assert!(!pane_has_dialog(&rows));
        }
    }

    #[test]
    fn a_dialog_next_to_the_editor_keeps_it_from_reading_as_idle() {
        for rows in [
            "Approve command?\n› 1. Yes\n  2. No",
            "  Allow this action?\n  1. Allow once\n  2. Deny this",
            "Do you want to proceed? [y/n]",
            "  Press enter to continue",
            "  Enter to confirm · Esc to cancel",
        ] {
            assert_eq!(
                read(&lines(&format!("{rows}\n{PLAIN}"))),
                Reading::Unknown,
                "{rows}"
            );
        }
    }

    #[test]
    fn the_workspace_picker_and_the_model_suggestion_are_limit_screens() {
        const CREDITS: &str = "  You've reached your workspace credit limit\n  Your workspace is out of credits. Ask your workspace owner to add more. Notify owner?\n\n\n  1. Yes (y)\n› 2. No (default) (n)\n\n  enter select · esc back";
        assert_eq!(read(&lines(CREDITS)), Reading::UsageLimit);
        assert_eq!(codex_editor(&lines(CREDITS)), None);
        let usage = "  Usage limit reached\n  Request a limit increase from your owner to continue\n  using codex. Request increase?\n\n› 1. Yes (y)\n  2. No (default) (n)\n\n  enter select · esc back";
        assert_eq!(read(&lines(usage)), Reading::UsageLimit);
        for changed in [
            CREDITS.replace("› 2. No", "  2. No"),
            CREDITS.replace("  1. Yes", "› 1. Yes"),
            CREDITS.replace("out of credits", "low on credits"),
            CREDITS.replace("enter select · esc back", "enter select"),
            format!("{CREDITS}\n\n{PLAIN}"),
        ] {
            assert_ne!(read(&lines(&changed)), Reading::UsageLimit, "{changed}");
        }

        const ADVICE: &str = "■ You’ve hit your usage limit. Try again at 3:13 PM.\n\n  Approaching rate limits\n  Switch to gpt-6.2-mini for lower credit usage?\n\n› 1. Switch to gpt-6.2-mini\n  2. Keep current model\n  3. Keep current model (never show again)\n\n  enter select · esc back";
        assert_eq!(read(&lines(ADVICE)), Reading::UsageLimit);
        assert_eq!(codex_editor(&lines(ADVICE)), None);
        assert!(codex_model_offer(&lines(ADVICE)));
        assert!(codex_model_offer(&lines(
            ADVICE.split_once('\n').unwrap().1
        )));
        assert!(!codex_model_offer(&lines(CREDITS)));
        assert!(!codex_model_offer(&lines(
            &ADVICE.replace("esc back", "esc")
        )));
        for changed in [
            ADVICE.replace(
                "■ You’ve hit your usage limit.",
                "■ Something else happened.",
            ),
            ADVICE.replace("■ You’ve hit", "  ■ You’ve hit"),
            ADVICE.replace("› 1. Switch", "  1. Switch"),
            ADVICE.replace("  2. Keep", "› 2. Keep"),
            ADVICE.replace("1. Switch to gpt-6.2-mini", "1. Switch to gpt-6.2-max"),
            ADVICE.replace("Approaching rate limits", "Rate limits"),
            ADVICE.replace("3:13 PM.\n", "3:13 PM.\n\n› ok\n"),
        ] {
            assert_ne!(read(&lines(&changed)), Reading::UsageLimit, "{changed}");
        }
    }

    #[test]
    fn logo_motion_preserves_every_cell_in_the_composer() {
        let frame = |text: &str| {
            let mut screen = crate::VtScreen::new(24, 90, 0);
            screen.feed(text.replace('\n', "\r\n").as_bytes());
            codex_logo_frame(&screen)
        };
        let prompt = PLAIN.replace("Ask Codex to do anything", "Investigate ⣶");
        let shown = format!("  ⣀⣤⣶⣿\n\n{prompt}");
        let first = frame(&shown);
        assert!(first.is_some());
        assert_eq!(first, frame(&shown.replace("⣀⣤⣶⣿", "⣿⠿⠋⠉")));
        for changed in [
            shown.replace("Investigate ⣶", "Investigate ⣿"),
            shown.replace("⣀", "x"),
            shown.replace("ultra", "medium"),
            format!("\n{shown}"),
        ] {
            assert_ne!(first, frame(&changed));
        }
        assert!(frame(&prompt).is_none());
        // An unrelated spinner must keep the screen moving even when
        // a logo is also present.
        let spinner = format!("⠋ Running a tool\n{shown}");
        assert_ne!(frame(&spinner), frame(&spinner.replace('⠋', "⠙")));
        assert!(frame(&format!("⠋ Running a tool\n{prompt}")).is_none());
        assert!(frame(&format!("⣿⠿⠋⠉\n{NOTICE}\n\n{PLAIN}")).is_none());
        assert!(
            frame(&format!(
                "⣿⠿⠋⠉\n• Working (9s • esc to interrupt)\n\n{PLAIN}"
            ))
            .is_none()
        );
    }

    #[test]
    fn wrapped_paths_and_session_titles_keep_the_whole_codex_editor() {
        use crate::{PromptEcho, ProviderKind, VtScreen, prompt_echo};
        let idle = "› Ask Codex to do anything";
        let title = "  GPT-6.3-Astra persistent · ~/work · Resume the\n  interrupted build · Main [default]";
        let path = "  gpt-5.4 default · /workspace/projects/\n  demo/core";
        let keys = "  ← for agents · ? for shortcuts";
        let rule = "─".repeat(66);
        for footer in [title, path] {
            for border in ["", &rule] {
                for hints in ["", keys] {
                    let frame = format!("{idle}\n{border}\n{footer}\n{hints}");
                    assert_eq!(read(&lines(&frame)), Reading::Idle, "{frame}");
                    assert_eq!(above(NOTICE, &frame), Reading::UsageLimit);
                    let text = frame.replace(idle, "› Complete the\n  interrupted build");
                    let mut screen = VtScreen::new(16, 70, 0);
                    screen.feed(text.replace('\n', "\r\n").as_bytes());
                    assert_eq!(
                        prompt_echo(
                            ProviderKind::Codex,
                            &screen,
                            "Complete the interrupted build"
                        ),
                        Some(PromptEcho::Complete),
                        "{text}"
                    );
                }
            }
        }
        for bad in [
            title.replace("Main", "Side"),
            title.replace("interrupted build", "› my draft"),
            title.replace("interrupted build", "1. Approve"),
            title.replace(" · Resume the", ""),
            title.replace(" [default]", " [default] proceed"),
            path.replace("demo/core", "unrelated prose"),
            path.replace("demo/core", "../"),
            path.replace("demo/core", "› yes"),
            path.replace("projects/", "projects"),
            path.replace("demo/core", "demo/\n  my notes"),
            path.replace("demo/core", "demo/core\n  more"),
            path.replace("demo/core", "demo-\n  › yes"),
            path.replace("demo/core", "demo-\n  yes"),
            format!("{path}\n  Enter to confirm"),
            format!("{title}\n  1. Allow"),
        ] {
            assert_eq!(
                read(&lines(&format!("{idle}\n\n{bad}"))),
                Reading::Unknown,
                "{bad}"
            );
        }
        let mut long = vec!["› The first line".to_string()];
        long.extend((1..=38).map(|n| format!("  line {n}")));
        long.extend(lines(&format!("\n{path}")));
        assert!(shows_draft(&long));
    }

    // [limit.safe] Codex 0.180 shortens a long folder on its third
    // status row. The end of the folder can be elided, never the draft.
    #[test]
    fn a_narrow_codex_editor_can_end_a_wrapped_path_with_an_ellipsis() {
        use crate::{CodexState, PromptEcho, ProviderKind, VtScreen, classify_codex, prompt_echo};
        let rule = "─".repeat(40);
        let keys = "  ← for agents · ? for shortcuts";
        let frame = format!(
            "{rule}\r\n› Ask Codex to do anything\r\n{rule}\r\n  GPT-6.3 Astra max · /work/projects/\r\n  terminal-editor/long-folder-name-\r\n  session/build-for-macos-…\r\n{keys}"
        );
        let draw = |text: &str, cols| {
            let mut screen = VtScreen::new(24, cols, 0);
            screen.feed(text.as_bytes());
            screen
        };
        let line = "Check the interrupted request";
        let draft = frame.replace("Ask Codex to do anything", line);
        // A taller draft can push the keys off the bottom of the screen.
        let tall = draft
            .replace("interrupted request", "interrupted\r\n  request")
            .replace(keys, "");
        assert_eq!(
            prompt_echo(ProviderKind::Codex, &draw(&tall, 40), line),
            Some(PromptEcho::Complete)
        );
        assert_eq!(classify_codex(&draw(&frame, 40)), CodexState::EmptyInputBox);
        assert_eq!(
            prompt_echo(ProviderKind::Codex, &draw(&draft, 40), line),
            Some(PromptEcho::Complete)
        );
        for other in [
            draft.replace(keys, ""),
            tall.replacen(&rule, "", 1),
            tall.replace("request", "reque"),
            tall.replace("Check the interrupted", "1. Yes"),
            draft.replace("session/build-for-macos-…", "1. Yes…"),
            draft.replace("session/build-for-macos-…", "another question…"),
            draft.replace("folder-name-", "folder-name"),
            draft.replace("Check the interrupted request", "interrupted request↑"),
        ] {
            assert_eq!(
                prompt_echo(ProviderKind::Codex, &draw(&other, 40), line),
                None
            );
        }
        assert_eq!(
            prompt_echo(ProviderKind::Codex, &draw(&draft, 100), line),
            None
        );
    }

    #[test]
    fn wrapped_main_badge_requires_the_complete_codex_footer() {
        use crate::{CodexState, PromptEcho, ProviderKind, VtScreen, classify_codex, prompt_echo};

        let rule = "─".repeat(80);
        let frame = [
            "• Saved the checkpoint.",
            "",
            &rule,
            "» Ask Codex to do anything",
            &rule,
            "  GPT-6.2-Sol ultra · ~/src/demo · Resume interrupted request · Main",
            "  [default]",
            "  ← for agents · ? for shortcuts                      ⚠ 3 warnings · f2 to view",
        ]
        .join("\r\n");
        let draw = |text: &str, width| {
            let mut vt = VtScreen::new(24, width, 16);
            for chunk in text.as_bytes().chunks(7) {
                vt.feed(chunk);
            }
            vt
        };
        let wide = frame.replace("\r\n  [default]", " [default]");
        for (text, width) in [(&wide, 110), (&frame, 80)] {
            assert_eq!(
                classify_codex(&draw(text, width)),
                CodexState::EmptyInputBox
            );
        }
        for changed in [
            frame.replace("Ask Codex to do anything", "my draft"),
            frame.replace("Ask Codex to do anything", "\r\n  wrapped draft"),
            frame.replace("• Saved the checkpoint.", "› 1. Allow once\r\n  2. Deny"),
            frame.replace(" · Main", " · Side"),
            frame.replace(&rule, ""),
            frame.replace("  [default]", "[default]"),
            frame.replace("[default]", "[default] run this"),
            frame.replace("[default]", "[default] run this…"),
            frame.replace("[default]", "[allow]"),
            frame.replace("for shortcuts", "to confirm"),
            frame.split_once("  ←").unwrap().0.to_owned(),
        ] {
            assert_eq!(
                classify_codex(&draw(&changed, 80)),
                CodexState::Unknown,
                "{changed}"
            );
        }
        let hidden = draw(
            &frame.replace("Ask Codex to do anything", "[Pasted Content 4777 chars]"),
            80,
        );
        assert_eq!(classify_codex(&hidden), CodexState::Unknown);
        for (count, echo) in [(4777, Some(PromptEcho::Complete)), (4776, None)] {
            assert_eq!(
                prompt_echo(ProviderKind::Codex, &hidden, &"x".repeat(count)),
                echo
            );
        }
    }

    #[test]
    fn wrapped_session_title_does_not_hide_a_codex_limit() {
        let screen = concat!(
            "› Vapor: A pull request merged.\n\n",
            "■ You've hit your usage limit. Visit https://chatgpt.com/\n",
            "settings/usage to purchase more credits or try again at\n",
            "Dec 21st, 2026 6:02 PM.\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n",
            "────────────────────────────────────────────────────────\n",
            "› Ask Codex to do anything\n",
            "────────────────────────────────────────────────────────\n",
            "  GPT-6.3-Astra persistent · ~ · Vapor: Pull requests\n",
            "  example/build#10, example/build#11, example/build…\n",
            "  ← for agents             ⚠ 3 warnings · f2 to view"
        );
        assert_eq!(read(&lines(screen)), Reading::UsageLimit);
        for other in [
            screen.replace("Ask Codex to do anything", "my draft"),
            screen.replace("  example/build#", "› example/build#"),
            screen.replace("  example/build#", "  1. Allow once "),
            screen.replace("  ← for agents", "  enter select · esc back"),
            screen.replace("Dec 21st, 2026 6:02 PM.", "Dec 21st.\n• Work resumed."),
        ] {
            assert_ne!(read(&lines(&other)), Reading::UsageLimit, "{other}");
        }
    }

    #[test]
    fn persistent_footer_survives_the_first_codex_redraw_after_a_switch() {
        let frame = |footer: &str| {
            format!(
                ">_ OpenAI Codex (v0.178.0)\n   ~/src/demo\n\n  Local  ^x b cycle\n\
                 ────────────────────────────────────────────────────────\n\
                 › Ask Codex to do anything\n\
                 ────────────────────────────────────────────────────────\n  GPT-6.3-Astra persistent · ~/src/demo\n  {footer}"
            )
        };
        for hints in [
            "← for agents   ∞ Persistent · ⚠ 3 warnings · f2 to view",
            "← for agents      ∞ Persistent",
            "← for agents        ∞ Persistent (2m 58s) · ⚠ 2 · f2",
        ] {
            let idle = frame(hints);
            assert_eq!(read(&lines(&idle)), Reading::Idle, "{idle}");
            let working = idle.replace("  Local", "• Working (2s · esc to interrupt)\n  Local");
            assert_eq!(read(&lines(&working)), Reading::Working);
            let refused = idle.replace("  Local  ^x b cycle", "■ You've hit your usage limit.");
            assert_eq!(read(&lines(&refused)), Reading::UsageLimit);
            let drafted = idle.replace("Ask Codex to do anything", "leave my draft here");
            assert!(shows_draft(&lines(&drafted)));
            assert_eq!(read(&lines(&drafted)), Reading::Unknown);
        }
        for hints in [
            "← for agents   ∞ Persistent (allow once) · ⚠ 2 · f2",
            "← for agents   ∞ Persistent · ⚠ 2 · enter to accept",
            "← for agents   ∞ Persistent + a draft",
        ] {
            assert_eq!(read(&lines(&frame(hints))), Reading::Unknown, "{hints}");
        }
    }

    #[test]
    fn working_codex_drops_shortcuts_while_echoing_a_side_question() {
        use crate::{
            PromptEcho, ProviderKind, VtScreen, has_empty_working_composer,
            prompt_echo_while_working,
        };

        let prompt = "/btw Vapor: Which checks passed before the release?";
        let rule = "─".repeat(65);
        let model = "  GPT-6.3-Astra persistent · ~/work · Test inbox · Main";
        let frame = |draft: &str, model: &str, hint: &str| {
            let mut screen = VtScreen::new(24, 67, 0);
            screen.feed(
                format!(
                    "• Working (12s • esc to interrupt)\r\n{rule}\r\n› {draft}\r\n{rule}\r\n{model}\r\n  {hint}"
                )
                .as_bytes(),
            );
            screen
        };
        let echo =
            |screen: &VtScreen| prompt_echo_while_working(ProviderKind::Codex, screen, prompt);
        let wrapped = format!("{model}\r\n  [default]");
        for status in [model, &wrapped] {
            let empty = frame(
                "Ask Codex to do anything",
                status,
                "← for agents   ∞ Persistent (12s)",
            );
            assert!(has_empty_working_composer(ProviderKind::Codex, &empty));
            for hint in [
                "                            ∞ Persistent (13s)",
                "tab to queue message",
            ] {
                let draft = frame(prompt, status, hint);
                assert_eq!(echo(&draft), Some(PromptEcho::Complete), "{status} {hint}");
                assert!(!has_empty_working_composer(ProviderKind::Codex, &draft));
                assert_eq!(echo(&frame(&format!("{prompt} edit"), status, hint)), None);
            }
            for bad in [
                "∞ Persistent (allow once)",
                "∞ Persistent (13s) · enter to accept",
                "tab to queue message or confirm",
            ] {
                assert_eq!(echo(&frame(prompt, status, bad)), None, "{bad}");
            }
        }
    }

    #[test]
    fn codex_can_drop_any_shortcut_when_a_draft_arrives() {
        use crate::{PromptEcho, ProviderKind, VtScreen, prompt_echo, prompt_echo_while_working};

        let prompt = "Vapor: The build failed. Read the log.";
        for keys in [
            "⌃/ for side",
            "^/ for side",
            "⌃/ to switch · ⌃c to archive",
            "^c to archive",
            "tab to queue message",
            "tab to queue message · ⌃/ for side",
            "← for agents · ? for shortcuts · ^/ for side",
        ] {
            for status in [
                "",
                "⚠ 3 warnings · f2 to view",
                "∞ Persistent",
                "∞ Persistent (12s) · ⚠ 1 · f2",
            ] {
                let hint = format!("{keys:<50}{status}");
                let frame = |activity: &str, text: &str, hints: &str| {
                    let mut screen = VtScreen::new(16, 96, 0);
                    screen.feed(
                        format!(
                            "{activity}\r\n\r\n» {text}\r\n\r\n  \
                             GPT-6.3 Astra ultra · ~ · Review build · Main [default]\r\n  {hints}"
                        )
                        .as_bytes(),
                    );
                    screen
                };
                let echo = |screen: &VtScreen| prompt_echo(ProviderKind::Codex, screen, prompt);
                let idle = frame("• Done.", prompt, &hint);
                assert_eq!(echo(&idle), Some(PromptEcho::Complete), "{hint}");
                let busy = frame("• Working (12s • esc to interrupt)", prompt, &hint);
                assert_eq!(echo(&busy), None);
                assert_eq!(
                    prompt_echo_while_working(ProviderKind::Codex, &busy, prompt),
                    Some(PromptEcho::Complete),
                    "{hint}"
                );
                for blocked in [
                    frame("• Done.", &format!("{prompt} edit"), &hint),
                    frame("› 1. Allow\r\n  2. Deny", prompt, &hint),
                    frame("• Done.", prompt, &format!("{hint} · enter to confirm")),
                    frame("• Done.", prompt, &format!("{keys}  ⚠ 1 · enter to accept")),
                ] {
                    assert_eq!(echo(&blocked), None, "{:?}", blocked.visible_lines());
                }
            }
        }
    }

    #[test]
    fn a_draft_above_the_persistent_badge_with_warnings_is_ours_to_send() {
        // Regression: with a draft in the editor Codex drops its shortcut hints, and the
        // row under the model shows only the badge and the warning count. That row was not
        // read as part of the footer, so no editor was found, a typed Vapor notice was never
        // recognised, and it was left unsent.
        use crate::{PromptEcho, ProviderKind, VtScreen};
        let prompt = "Vapor: The check build failed on example/repo#7. Fix it and push.";
        let frame = |text: &str, hint: &str| {
            let mut screen = VtScreen::new(24, 80, 0);
            screen.feed(
                format!(
                    "• Done.\r\n\r\n› {text}\r\n\r\n  GPT-6.3-Astra persistent · ~ · Test inbox · Main [default]\r\n{hint}"
                )
                .as_bytes(),
            );
            screen
        };
        let echo = |screen: &VtScreen| crate::prompt_echo(ProviderKind::Codex, screen, prompt);
        for hint in [
            "                                   ∞ Persistent · ⚠ 5 warnings · f2 to view",
            "                                       ∞ Persistent · ⚠ 1 warning · f2 to view",
            "                                            ∞ Persistent (5s) · ⚠ 5 · f2",
        ] {
            assert_eq!(
                echo(&frame(prompt, hint)),
                Some(PromptEcho::Complete),
                "{hint}"
            );
            assert_eq!(
                echo(&frame(&format!("{prompt} edit"), hint)),
                None,
                "{hint}"
            );
        }
        // The same row under a draft typed while a turn runs, as for a side-chat message.
        let mut working = VtScreen::new(24, 80, 0);
        working.feed(
            format!(
                "• Working (12s • esc to interrupt)\r\n\r\n› {prompt}\r\n\r\n  GPT-6.3-Astra persistent · ~ · Test inbox · Main\r\n                                            ∞ Persistent (12s) · ⚠ 2 · f2"
            )
            .as_bytes(),
        );
        assert_eq!(
            crate::prompt_echo_while_working(ProviderKind::Codex, &working, prompt),
            Some(PromptEcho::Complete)
        );
        assert!(!crate::has_empty_working_composer(
            ProviderKind::Codex,
            &working
        ));
        for bad in [
            "  ∞ Persistent · ⚠ 5 warnings · enter to accept",
            "  ∞ Persistent (allow once) · ⚠ 5 · f2",
            "  ∞ Persistent ⚠ 5 · f2",
            "  ∞ Persistent · ⚠ five · f2",
        ] {
            assert_eq!(echo(&frame(prompt, bad)), None, "{bad}");
        }
    }

    #[test]
    fn status_rows_are_the_clients_own() {
        for row in [
            "GPT-6.2-Astra high · ~/work",
            "gpt-6.2-astra default · ~ · Main [default]",
            "GPT-6.1 Terra xhigh · /tmp",
            "GPT-6.3-Astra persistent · ~/src/demo · Review the example · Main [default]",
        ] {
            assert!(model_footer(row), "{row}");
        }
        for row in [
            "GPT-6.2-Astra · ~/work",
            "GPT-6.2-Astra high",
            "Gemini 4 high · ~",
            "a draft about gpt-6 · high",
        ] {
            assert!(!model_footer(row), "{row}");
        }
        assert!(warning_footer("⚠ 1 warning · f2 to view"));
        assert!(warning_footer("⚠ 12 warnings · f2 to view"));
        assert!(!warning_footer("⚠ weekly limit: 0% left"));
    }

    fn join_side_by_side(left: &[&str], right: &[&str], width: usize) -> Vec<String> {
        let len = left.len().max(right.len());
        (0..len)
            .map(|i| {
                let l = left.get(i).copied().unwrap_or("");
                let r = right.get(i).copied().unwrap_or("");
                let pad = width.saturating_sub(l.chars().count());
                format!("{l}{}│{r}", " ".repeat(pad)).trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn a_wrapped_side_title_preserves_focus_in_the_main_editor() {
        let left = [
            "• Done.",
            "",
            "",
            "",
            "",
            "» Vapor: Check the build.",
            "",
            "  GPT-6.3 Astra xhigh · ~/work · Test. · Main [default]",
            "  ⌃/ for side",
        ];
        let right = [
            " Read the … ×                     +  ›",
            "",
            "› Read the test log.",
            "",
            "• Done.",
            "›",
            "",
            "  GPT-6.3 Astra xhigh · ~/work · Read",
            "  the test log.",
        ];
        let frame = join_side_by_side(&left, &right, 79).join("\r\n");
        let echo = |text: &str| {
            let mut screen = crate::VtScreen::new(16, 120, 0);
            screen.feed(text.as_bytes());
            crate::prompt_echo(
                crate::ProviderKind::Codex,
                &screen,
                "Vapor: Check the build.",
            )
        };
        assert_eq!(echo(&frame), Some(crate::PromptEcho::Complete));
        let whole = frame
            .replace(
                "│  GPT-6.3 Astra xhigh · ~/work · Read",
                "│  GPT-6.3 Astra xhigh · ~/work/site ·",
            )
            .replace("│  the test log.", "│  Read the test log.");
        assert_eq!(echo(&whole), Some(crate::PromptEcho::Complete));
        for blocked in [
            frame.replace("│›\r", "│› my notes\r"),
            frame.replace("│›\r", "│»\r"),
            frame.replace("│  the test log.", "│  other words"),
            frame.replace("│  the test log.", "│  enter to confirm"),
            frame.replace("│  the test log.", "│  1. Allow"),
            frame.replace("×", "x"),
        ] {
            assert_eq!(echo(&blocked), None, "{blocked}");
        }
    }

    /// Codex 0.180.0 with the keyboard in Main and an answered question in the side tab: Main's
    /// own rows, the side pane's tab bar, and the status rows under its editor.
    fn main_beside_side_tab(
        (cols, divider): (usize, usize),
        main: &[&str],
        bar: &str,
        status: &[&str],
    ) -> crate::VtScreen {
        const ROWS: usize = 16;
        let mut left = vec![""; ROWS - main.len()];
        left.extend(main);
        let mut side = vec![
            bar,
            "",
            "› Vapor: [from build] How did",
            "  the checks go?",
            "",
        ];
        side.extend(["• All checks passed.", "", "  Worked for 1s • 4:18 AM"]);
        side.resize(ROWS - status.len() - 3, "");
        side.extend(["›", ""]);
        side.extend(status);
        let frame = join_side_by_side(&left, &side, divider);
        let mut screen = crate::VtScreen::new(ROWS, cols, 0);
        screen.feed(frame.join("\r\n").as_bytes());
        assert_eq!(
            screen.visible_lines(),
            frame,
            "a row wider than the terminal"
        );
        screen
    }

    const RULE: &str = "────────────────────────────────";
    const MAIN_KEYS: &str = "  ← for agents · ? for shortcuts · ⌃/ for side";
    /// Main's editor and status rows, and the same in the 63 columns that a terminal of 100 leaves.
    const WIDE_MAIN: [&str; 5] = [
        RULE,
        "› Ask Codex to do anything",
        RULE,
        "  GPT-6.3 Astra xhigh · ~/work · Prepare the next release · Main [default]",
        MAIN_KEYS,
    ];
    const NARROW_MAIN: [&str; 6] = [
        RULE,
        "› Ask Codex to do anything",
        RULE,
        "  GPT-6.3 Astra xhigh · ~/work · Prepare the next release ·",
        "  Main [default]",
        MAIN_KEYS,
    ];

    /// The terminal's width, the divider's column, the side pane's tab bar, and its status rows,
    /// as Codex 0.180.0 draws them.
    type SideRows = (usize, usize, &'static str, &'static [&'static str]);
    /// The status rows show the tab's name, whole or cut.
    const NAMED_SIDE_TABS: [SideRows; 13] = [
        (
            163,
            108,
            " Coordinate… ×                                  +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work · Coordinate release",
                "  checks after merg",
            ],
        ),
        (
            100,
            63,
            " Coordinat… ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Coordinate release checks after",
                "  merg",
            ],
        ),
        // More tabs than fit, on the left and on the right.
        (
            100,
            63,
            "‹  Read th… ×   Coordin… ×    +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Coordinate release checks after",
                "  merg",
            ],
        ),
        (
            100,
            63,
            "‹  Coordin… ×   Read th… ×  › +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Coordinate release checks after",
                "  merg",
            ],
        ),
        (
            100,
            63,
            "   Read th… ×   Coordin… ×  › +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Coordinate release checks after",
                "  merg",
            ],
        ),
        (
            100,
            63,
            "   Coordin… ×   Read th… ×  › +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Coordinate release checks after",
                "  merg",
            ],
        ),
        // A name with the sign that closes a tab.
        (
            100,
            63,
            " Grid 3×4 … ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Grid 3×4 with room for a name",
            ],
        ),
        // The folder breaks at a hyphen, and a part longer than the row breaks anywhere.
        (
            200,
            133,
            " Coordinate re… ×                                           +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-project-name/worktrees/side-",
                "  question-fix · Coordinate release checks after merg",
            ],
        ),
        (
            163,
            108,
            " Coordinate… ×                                  +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/",
                "  cache/0123456789abcdef0123456789abcdef0123456789abcd",
                "  ef/site · Coordinate release checks after merg",
            ],
        ),
        // The third row is the last, with a cut name.
        (
            130,
            86,
            " Coordinat… ×                        +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-project-",
                "  name/worktrees/side-question-fix/nightly-",
                "  build · Coordinate release checks after…",
            ],
        ),
        (
            100,
            63,
            " Read the … ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-",
                "  project-name/worktrees/release-",
                "  checks/packages/nightly-2 · Read…",
            ],
        ),
        // A name that fits on the tab, and one that starts its row like an answer in a menu.
        (
            100,
            63,
            " Re-run     ×                 +  ›",
            &["  GPT-6.3 Astra xhigh · ~/app · Re-", "  run"],
        ),
        (
            100,
            63,
            " Allow two… ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/work ·",
                "  Allow two builds at once",
            ],
        ),
    ];
    /// The folder leaves no room for the name, or the tab has none yet.
    const NAMELESS_SIDE_TABS: [SideRows; 4] = [
        (
            100,
            63,
            " Coordinat… ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-",
                "  project-name/worktrees/side-",
                "  question-fix/nightly-build ·…",
            ],
        ),
        (
            100,
            63,
            " Coordinat… ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-",
                "  project-name/worktrees/side-",
                "  question-fix/packages/nightly-…",
            ],
        ),
        (
            100,
            63,
            " Side chat  ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh · ~/src/long-",
                "  project-name/worktrees/build",
            ],
        ),
        // The folder moves to its own row.
        (
            100,
            63,
            " Side chat  ×                 +  ›",
            &[
                "  GPT-6.3 Astra xhigh ·",
                "  ~/202612300000/release-checks/",
                "  worktrees",
            ],
        ),
    ];

    fn side_tabs() -> impl Iterator<Item = SideRows> {
        NAMED_SIDE_TABS.into_iter().chain(NAMELESS_SIDE_TABS)
    }

    fn main_rows(cols: usize) -> &'static [&'static str] {
        if cols > 100 { &WIDE_MAIN } else { &NARROW_MAIN }
    }

    #[test]
    fn an_answered_side_tab_leaves_main_free_whatever_its_name_and_width() {
        let codex = crate::ProviderKind::Codex;
        for (cols, divider, bar, status) in side_tabs() {
            let screen = |main: &[&str]| main_beside_side_tab((cols, divider), main, bar, status);
            let main = main_rows(cols);
            let idle = screen(main);
            assert_eq!(
                crate::classify_codex(&idle),
                crate::CodexState::EmptyInputBox,
                "{cols} {bar} {status:?}"
            );
            assert!(!crate::has_empty_working_composer(codex, &idle));

            let mut turn = vec!["• Working (18s • esc to interrupt)", ""];
            turn.extend(main);
            let working = screen(&turn);
            assert_eq!(crate::classify_codex(&working), crate::CodexState::Working);
            assert!(
                crate::has_empty_working_composer(codex, &working),
                "{cols} {bar} {status:?}"
            );

            // The next message can be read back in Main before Enter.
            let mut draft = main.to_vec();
            draft[1] = "› Vapor: Check the build.";
            let echo = crate::prompt_echo(codex, &screen(&draft), "Vapor: Check the build.");
            assert_eq!(echo, Some(crate::PromptEcho::Complete), "{cols} {bar}");

            // A question in Main belongs to Main, not to a row across both panes.
            let lines = idle.visible_lines();
            assert!(split_side_panes(&lines).is_some());
            let mut asks = vec!["", "  Would you like to run the following command?", ""];
            asks.extend(["› 1. Yes, proceed (y)", "  2. No (esc)", ""]);
            asks.push("  Press enter to confirm or esc to cancel");
            let asking = screen(&asks).visible_lines();
            assert!(split_side_panes(&asking).is_some(), "{cols} {bar}");
        }
    }

    /// What the screen shows with `prompt` in the side tab's editor.
    fn with_side_prompt(
        (cols, divider, bar, status): (usize, usize, &str, &[&str]),
        prompt: &str,
    ) -> crate::CodexState {
        let screen = main_beside_side_tab((cols, divider), main_rows(cols), bar, status);
        let text = screen.visible_lines().join("\r\n");
        let mut again = crate::VtScreen::new(16, cols, 0);
        again.feed(text.replace("│›\r", &format!("│{prompt}\r")).as_bytes());
        crate::classify_codex(&again)
    }

    #[test]
    fn a_side_tab_that_holds_anything_else_keeps_main_closed() {
        let free = crate::CodexState::EmptyInputBox;
        for tab in side_tabs() {
            assert_eq!(with_side_prompt(tab, "›"), free, "{tab:?}");
            for prompt in ["› my notes", "»", "› 1. Allow"] {
                assert_ne!(with_side_prompt(tab, prompt), free, "{prompt} {tab:?}");
            }
        }
        for (cols, divider, bar, status) in NAMED_SIDE_TABS {
            // Another tab's name, none, and a bar without a button that closes a tab.
            for bar in [" Review t… ×  +  ›", " … ×  +  ›", &bar.replace('×', "x")] {
                let tab = (cols, divider, bar, status);
                assert_ne!(with_side_prompt(tab, "›"), free, "{tab:?}");
            }
        }

        // The start of a name proves it only where the tab or the status row is cut.
        for (bar, name) in [
            (
                " Re-run     ×                 +  ›",
                "  Re-run the checks that failed",
            ),
            (" Coordinat… ×                 +  ›", "  Coordinate"),
            (" Coordinat… ×                 +  ›", "  Coord"),
        ] {
            let rows = ["  GPT-6.3 Astra xhigh · ~/work ·", name];
            let is_start = name == "  Coordinate";
            let state = with_side_prompt((100, 63, bar, &rows), "›");
            assert_eq!(state == free, is_start, "{bar} {name}");
        }

        let bar = " Coordinat… ×                 +  ›";
        let model = "  GPT-6.3 Astra xhigh · ~/work ·";
        // `release` fits on the row before it, so Codex did not break these rows.
        let early = [model, "  Coordinate", "  release checks after merg"];
        assert_ne!(with_side_prompt((100, 63, bar, &early), "›"), free);
        // Codex indents every row.
        let flush = [model, "Coordinate release checks after", "merg"];
        assert_ne!(with_side_prompt((100, 63, bar, &flush), "›"), free);
        // Rows without a name hold a folder and nothing else.
        for (first, last) in [
            ("~/src/long-", "enter to confirm"),
            ("~/src/long-", "1. Allow this"),
            ("~/src/long-", "› yes"),
            ("src/longer-", "project-name…"),
        ] {
            let rows = [
                format!("  GPT-6.3 Astra xhigh · {first}"),
                format!("  {last}"),
            ];
            let rows = [rows[0].as_str(), rows[1].as_str()];
            assert_ne!(with_side_prompt((100, 63, bar, &rows), "›"), free, "{last}");
        }
    }

    #[test]
    fn a_side_tabs_name_can_hold_any_words_only_under_a_bare_prompt_mark() {
        let rows = |rows: &[&str]| rows.iter().map(|row| row.to_string()).collect::<Vec<_>>();
        let below = rows(&[
            "",
            "  GPT-6.3 Astra xhigh · ~/work ·",
            "  Allow two builds at once",
        ]);
        let end = |editor: &str| {
            let above = rows(&[
                " Allow tw… ×                 +  ›",
                "",
                "• Done.",
                "",
                editor,
            ]);
            wrapped_model_end(&above, &below, 1, Some(36))
        };
        assert_eq!(end("›"), Some(2));
        for editor in [
            "› 1. Allow",
            "› my notes",
            "› Ask a follow-up question",
            "»",
        ] {
            assert_eq!(end(editor), None, "{editor}");
        }
    }

    #[test]
    fn mains_badge_can_take_its_own_row_under_a_long_folder() {
        let (cols, divider, bar, status) = NAMED_SIDE_TABS[1];
        let state = |rows: &[&str]| {
            let mut main = vec![RULE, "› Ask Codex to do anything", RULE];
            main.push("  GPT-6.3 Astra xhigh · ~/src/long-project-name/worktrees/");
            main.extend(rows);
            crate::classify_codex(&main_beside_side_tab((cols, divider), &main, bar, status))
        };
        let free = crate::CodexState::EmptyInputBox;
        for (row, separator, last) in [
            (
                "  release-checks/packages/builds · Prepare the next release",
                " ·",
                "  Main [default]",
            ),
            (
                "  release-checks/nightly · Prepare the next release",
                " · Main",
                "  [default]",
            ),
            (
                "  release-checks/packages/nightly-2 · Prepare the next release",
                "",
                "  · Main [default]",
            ),
        ] {
            let whole = format!("{row}{separator}");
            assert_eq!(state(&[&whole, last, MAIN_KEYS]), free, "{whole} / {last}");
            let more = format!("{last} yes");
            assert_ne!(state(&[&whole, &more, MAIN_KEYS]), free, "{whole} / {more}");
            // Half a badge needs its start on the row above and the shortcuts under it.
            if !separator.is_empty() {
                assert_ne!(state(&[row, last, MAIN_KEYS]), free, "{row} / {last}");
                assert_ne!(state(&[&whole, last]), free, "{whole} / {last}");
            }
        }
    }

    #[test]
    fn a_queued_btw_is_not_an_empty_composer_receipt() {
        for activity in ["• Working (1s • esc to interrupt)", ""] {
            let frame = format!(
                "{activity}\n• Queued follow-up inputs\n  ↳ /btw Vapor: [from build] Status?\n    ⇧← edit last queued message\n\n\
                 › Ask Codex to do anything\n\n  GPT-6.3-Astra persistent · ~/work\n  ← for agents · ? for shortcuts"
            );
            let free = |text: &str| {
                has_empty_working_composer(&lines(text), Some(91))
                    || read(&lines(text)) == Reading::Idle
            };
            assert!(!free(&frame));
            assert!(!free(&frame.replace("Vapor: [from build] ", "")));
            assert!(free(&frame.replace("/btw Vapor: ", "")));
        }
    }

    #[test]
    fn a_message_that_the_client_still_holds_is_seen_above_the_editor() {
        let holds = |above: &str| {
            codex_holds_messages(&lines(&format!(
                "■ You've hit your usage limit.\n\n{above}\n\n› Ask Codex to do anything\n\n  \
                 GPT-6.3-Astra persistent · ~/work"
            )))
        };
        for head in [
            "• Queued follow-up inputs",
            "• Messages to be submitted at end of turn",
            "• Messages to be submitted after next tool call (press esc to\n  interrupt and send \
             immediately)",
        ] {
            let message = "  ↳ Then publish it.\n\n    Tell me when it is out.";
            assert!(holds(&format!("{head}\n{message}")), "{head}");
            let hint = "    ⇧← edit last queued message";
            assert!(holds(&format!("{head}\n{message}\n{hint}")), "{head}");
            assert!(!holds(&format!("{head}\n{message}\n• Published.")));
        }
        assert!(!holds(
            "• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer"
        ));
        assert!(!holds(
            "• Ran the export\n  ↳ Interacted with background terminal"
        ));
        assert!(!holds(""));
    }

    #[test]
    fn a_full_screen_side_question_never_admits_the_next_message() {
        for activity in ["• Working (1s • esc to interrupt)", "  Worked for 1s"] {
            let frame = format!(
                " Vapor: Status? ×          +  ›\n\n› Vapor: Status?\n\n{activity}\n\n\
                 › Ask a follow-up question\n\n  GPT-6.3-Astra default · ~/work · Vapor: Status? · Agent\n  ← for agents · Side from main thread · ⌃/ to switch"
            );
            for view in [
                frame.clone(),
                format!("$ vapor codex --no-alt-screen\n{frame}"),
                frame.replace("Vapor: Status?", "Build │ Status?"),
            ] {
                assert!(
                    !has_empty_working_composer(&lines(&view), Some(91)),
                    "{view}"
                );
                assert_ne!(read(&lines(&view)), Reading::Idle, "{view}");
                assert_eq!(codex_editor(&lines(&view)), None);
                let draft = view.replace("Ask a follow-up question", "/btw Vapor: Next?");
                assert_eq!(draft_for_enter_while_working(lines(&draft), 91), None);
            }
        }
    }

    #[test]
    fn codex_side_receipt_needs_the_submitted_question_on_the_focused_tab() {
        let prompt = "/btw Vapor: [from build] How did the checks go?";
        let tab = [
            " Vapor: [f… ×                      +  ›",
            "",
            "› Vapor: [from build] How did the",
            "  checks go?",
            "",
            "• Working (1s • esc to interrupt)",
            "",
            "› Ask a follow-up question",
            "",
            "  GPT-6.3-Astra default · ~/work ·",
            "  Vapor: [from build] How… · Agent",
            "  ← for agents · ? for shortcuts",
        ];
        let receipt = |frame: &str, expected: &str| {
            let mut screen = crate::VtScreen::new(16, 120, 0);
            screen.feed(frame.as_bytes());
            crate::classify::codex_btw_received(&screen, expected)
        };
        let received = |frame: &str| receipt(frame, prompt);
        let main = [
            "• Working (18s)",
            "",
            "›",
            "",
            "  GPT-6.3-Astra persistent · ~/work",
        ];
        for frame in [
            tab.join("\r\n"),
            join_side_by_side(&main, &tab, 79).join("\r\n"),
        ] {
            assert!(received(&frame), "{frame}");
            assert!(received(&format!(
                "$ vapor codex --no-alt-screen\r\n{frame}"
            )));
            for (prefix, tab) in [("Build │ ", "Build │ H…"), ("", "How did…")] {
                let bare = frame
                    .replace("Vapor: [f…", tab)
                    .replace("Vapor: [from build] ", prefix);
                assert!(
                    receipt(&bare, &format!("/btw {prefix}How did the checks go?")),
                    "{bare}"
                );
            }
            for changed in [
                frame.replace("checks go?", "tests go?"),
                frame.replace("checks go?", "checks"),
                frame.replace("checks go?", "checks go? edit"),
                frame.replace("Ask a follow-up question", "my edit"),
                frame.replace("×", "x"),
                frame.replace("› Vapor:", "› /btw Vapor:"),
                format!("{frame}\x1b[?2026h"),
            ] {
                assert!(!received(&changed), "{changed}");
            }
        }
    }

    // [sessions.open]
    #[test]
    fn a_side_tab_has_the_keyboard_only_with_an_empty_editor_of_its_own() {
        let has_it = |text: &str| {
            let mut screen = crate::VtScreen::new(16, 120, 0);
            screen.feed(text.as_bytes());
            crate::classify::codex_side_tab_has_keyboard(&screen)
        };
        let main = [
            "• Working (18s)",
            "",
            "›",
            "",
            "  GPT-6.3-Astra persistent · ~/work",
        ];
        let tab = [
            " Audit th… ×                      +  ›",
            "",
            "› How did the checks go?",
            "",
            "• All checks passed.",
            "",
            "› Ask a follow-up question",
            "",
            "  GPT-6.3-Astra default · ~/work ·",
            "  Audit the release checks",
            "  ← for agents · ? for shortcuts",
        ];
        for frame in [
            tab.join("\r\n"),
            join_side_by_side(&main, &tab, 79).join("\r\n"),
        ] {
            assert!(has_it(&frame), "{frame}");
            // The tab opens before Codex shows the question in it.
            let new = frame.replace("› How did the checks go?", "");
            assert!(has_it(&new), "{new}");
            for other in [
                // The person writes there, or a menu has taken the editor's place.
                frame.replace("Ask a follow-up question", "And the build?"),
                frame.replace("› Ask a follow-up question", "› 1. Yes, proceed (y)"),
                frame.replace("› Ask a follow-up question", ""),
                // Main's own editor, and a screen without a side tab.
                frame.replace("Ask a follow-up question", "Ask Codex to do anything"),
                frame.replace('×', "x"),
                format!("{frame}\x1b[?2026h"),
            ] {
                assert!(!has_it(&other), "{other}");
            }
        }
        // Main has the keyboard beside each of these tabs.
        for (cols, divider, bar, status) in side_tabs() {
            let screen = main_beside_side_tab((cols, divider), main_rows(cols), bar, status);
            assert!(
                !crate::classify::codex_side_tab_has_keyboard(&screen),
                "{cols} {bar}"
            );
        }
    }

    #[test]
    fn a_wrapped_session_title_without_a_main_badge_preserves_the_draft() {
        use crate::{
            PromptEcho, ProviderKind, VtScreen, has_empty_working_composer,
            prompt_echo_while_working,
        };

        let prompt = "/btw Vapor: What is the build status?";
        for (cols, title, tail) in [
            (80, "Local fixture client waiting for a", "response."),
            (67, "Local fixture client waiting", "for a response."),
        ] {
            let frame = |text: &str, suffix: &str, keys: &str| {
                let mut screen = VtScreen::new(24, cols, 0);
                let rows = format!(
                    "• Working (6s • esc to interrupt)\r\n\r\n› {text}\r\n\r\n  GPT-6.3-Astra persistent · ~/stage · {title}\r\n  {suffix}\r\n  {keys}"
                );
                screen.feed(rows.as_bytes());
                screen
            };
            let model = ProviderKind::Codex;
            for keys in [
                "← for agents · ? for shortcuts       ∞ Persistent (6s)",
                "← for agents · ? for shortcuts     ⚠ 1 warning · f2 to view",
            ] {
                let empty = frame("Ask Codex to do anything", tail, keys);
                assert!(has_empty_working_composer(model, &empty));
                assert_eq!(crate::classify_codex(&empty), crate::CodexState::Working);
                assert!(!has_empty_working_composer(
                    model,
                    &frame(prompt, tail, keys)
                ));
                assert!(!super::has_empty_working_composer(
                    &empty.visible_lines(),
                    Some(120)
                ));
            }
            let echo = |screen: &VtScreen| prompt_echo_while_working(model, screen, prompt);
            for hint in ["∞ Persistent (6s)", "tab to queue message"] {
                assert_eq!(echo(&frame(prompt, tail, hint)), Some(PromptEcho::Complete));
                assert_eq!(echo(&frame(&format!("{prompt} edit"), tail, hint)), None);
                for bad in [
                    "1. Approve",
                    "› draft",
                    "Enter to confirm",
                    "response. · Side",
                    "Allow once",
                ] {
                    assert_eq!(echo(&frame(prompt, bad, hint)), None, "{bad}");
                }
            }
            for unknown in ["", "Enter to confirm", "∞ Persistent (confirm)"] {
                assert_eq!(echo(&frame(prompt, tail, unknown)), None, "{unknown}");
            }
        }
    }

    #[test]
    fn a_persons_answer_panel_blocks_the_keyboard_even_when_wrapped_or_on_the_side() {
        let question = [
            "  Question 1/2 (2 unanswered)",
            "  Choose one option.",
            "  › 1. Yes, proceed  Do it.",
            "    2. No            Stop.",
            "  tab to add notes | enter to",
            "  submit answer | esc to interrupt",
        ];
        assert!(pane_has_dialog(&screen(&question)));
        let left = ["›", "", "  GPT-6 high · ~"];
        assert_ne!(
            read(&join_side_by_side(&left, &question, 32)),
            Reading::Idle
        );
    }

    #[test]
    fn wrapped_choices_still_require_the_same_model_and_all_three_labels() {
        let picker = [
            "  Approaching rate",
            "  limits",
            "  Switch to gpt-6-luna",
            "  for lower credit usage?",
            "",
            "› 1. Switch to",
            "     gpt-6-luna",
            "  2. Keep current",
            "     model",
            "  3. Keep current model",
            "     (never show again)",
            "",
            "  enter select ·",
            "  esc back",
        ];
        assert_eq!(read(&screen(&picker)), Reading::RateLimitWarning);
        for changed in [
            picker
                .join("\n")
                .replace("     gpt-6-luna", "     gpt-6-other"),
            picker.join("\n").replace("     model", "     subscription"),
            picker.join("\n").replace("     model", "  4. model"),
            picker.join("\n").replace("  esc back", "  esc exit"),
            picker.join("\n").replace("  2. Keep", "› 2. Keep"),
        ] {
            assert_eq!(read(&lines(&changed)), Reading::Unknown, "{changed}");
        }
    }

    #[test]
    fn a_narrow_rate_picker_yields_to_work_input_and_approval_in_the_other_pane() {
        let picker = [
            "  Approaching rate limits",
            "  Switch to gpt-6-luna for",
            "  lower credit usage?",
            "",
            "  1. Switch to gpt-6-luna",
            "› 2. Keep current model",
            "  3. Keep current model (never",
            "     show again)",
            "",
            "  enter select · esc back",
        ];
        assert_eq!(read(&screen(&picker)), Reading::RateLimitWarning);
        assert_eq!(read(&screen(&picker[..8])), Reading::RateLimitWarning);
        let split = |other: &[&str]| read(&join_side_by_side(&picker, other, 32));
        assert_eq!(
            split(&["›", "", "  GPT-6 high · ~"]),
            Reading::RateLimitWarning
        );
        assert_eq!(
            split(&["› draft", "", "  GPT-6 high · ~"]),
            Reading::Unknown
        );
        assert_eq!(
            split(&[
                "• Working (2s · esc to interrupt)",
                "›",
                "",
                "  GPT-6 high · ~"
            ]),
            Reading::Working
        );
        assert_eq!(
            split(&[
                "Would you like to run this command?",
                "› 1. Yes",
                "  2. No",
                "  enter to confirm · esc to cancel"
            ]),
            Reading::Unknown
        );
        for changed in [
            picker.join("\n").replace("lower credit", "less credit"),
            picker.join("\n").replace("     show again)", "› 4. Allow"),
            picker.join("\n").replace("  1. Switch", "› 1. Switch"),
            picker
                .join("\n")
                .replace("usage?", "usage?\n  Another request"),
        ] {
            assert_ne!(read(&lines(&changed)), Reading::RateLimitWarning);
        }
    }

    #[test]
    fn split_side_pane_preserves_usage_limit_working_idle_and_draft_safety() {
        // Exact layout captured from live Codex 0.177 with sidecar thread open (Main focused).
        let left_limited = [
            "• Finished the example build",
            "",
            "■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase",
            "more credits or try again at Dec 17th, 2026 8:30 AM.",
            "",
            "  1 background terminal running · /ps to view · /stop to close",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Check README examples · Main [default]",
            "  ← for agents · ? for shortcuts · ⌃/ for side",
        ];
        let right_idle = [
            "  Test result · 3 examples passed",
            "",
            "  Worked for 5s • 10:41 PM",
            "",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Review the guide",
            "",
        ];
        let split_main_focused = join_side_by_side(&left_limited, &right_idle, 96);
        assert_eq!(read(&split_main_focused), Reading::UsageLimit);
        assert_eq!(codex_editor(&split_main_focused), None);
        assert!(!shows_draft(&split_main_focused));

        // Focus switched to the side pane (`⌃/`): left has `›`, right has `» Ask a follow-up question`.
        let left_unfocused_limited = [
            "• Finished the example build",
            "",
            "■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase",
            "more credits or try again at Dec 17th, 2026 8:30 AM.",
            "",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Check README examples",
            "",
        ];
        let right_focused_idle = [
            "  Test result · 3 examples passed",
            "",
            "  Worked for 5s • Dec 11 at 10:41 PM",
            "",
            "",
            "» Ask a follow-up question",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Review the guide · Agent",
            "  ← for agents · ? for shortcuts · Side from main thread · main failed · ⌃/ to switch · ⌃c to archive",
        ];
        let split_side_focused =
            join_side_by_side(&left_unfocused_limited, &right_focused_idle, 96);
        assert_eq!(read(&split_side_focused), Reading::UsageLimit);
        assert!(!shows_draft(&split_side_focused));

        // When neither pane is at a limit: Main focused -> Idle; Side focused -> Unknown so
        // automated prompts are never typed into the side agent's editor.
        let left_idle = [
            "• All checks pass.",
            "─ Worked for 42s ─",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Main [default]",
            "  ← for agents · ? for shortcuts · ⌃/ for side",
        ];
        let right_short_idle = [
            "  Worked for 5s • 10:41 PM",
            "",
            "",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Side",
            "",
        ];
        assert_eq!(
            read(&join_side_by_side(&left_idle, &right_short_idle, 72)),
            Reading::Idle
        );

        let left_unfocused_idle = [
            "• All checks pass.",
            "─ Worked for 42s ─",
            "",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo",
            "",
        ];
        let right_focused_only_idle = [
            "  Worked for 5s • 10:41 PM",
            "",
            "",
            "» Ask a follow-up question",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Agent",
            "  ← for agents · ? for shortcuts · ⌃/ to switch",
        ];
        assert_eq!(
            read(&join_side_by_side(
                &left_unfocused_idle,
                &right_focused_only_idle,
                72
            )),
            Reading::Unknown
        );

        // If the side agent is still working while Main hit a limit, report Working until it settles.
        let right_working = [
            "• Working (8s • esc to interrupt)",
            "",
            "",
            "",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Side",
            "",
        ];
        assert_eq!(
            read(&join_side_by_side(&left_limited, &right_working, 96)),
            Reading::Working
        );

        // A draft typed in either pane is protected and keeps the reading Unknown.
        let right_draft = [
            "  Worked for 5s • 10:41 PM",
            "",
            "",
            "",
            "",
            "",
            "",
            "» check the budget numbers",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Side",
            "",
        ];
        let split_with_draft = join_side_by_side(&left_limited, &right_draft, 96);
        assert!(shows_draft(&split_with_draft));
        assert_eq!(read(&split_with_draft), Reading::Unknown);

        // Under `--no-alt-screen`, unsplit shell output above the inline split viewport neither
        // hides `UsageLimit` nor poisons `shows_draft`.
        let mut inline_viewport = vec![
            "$ vapor codex --no-alt-screen".to_string(),
            "Launching inline viewport...".to_string(),
            String::new(),
        ];
        inline_viewport.extend(split_main_focused.clone());
        assert_eq!(read(&inline_viewport), Reading::UsageLimit);
        assert!(!shows_draft(&inline_viewport));

        // When both panes draw `›`, focus cannot be assumed on Main if the right pane shows
        // a placeholder (`› Ask a follow-up question`), and a dialog in the right pane also
        // withholds `Idle`.
        let left_chevron_only = [
            "• All checks pass.",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo",
        ];
        let right_chevron_placeholder = [
            "  Worked for 5s",
            "› Ask a follow-up question",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Side",
        ];
        assert_eq!(
            read(&join_side_by_side(
                &left_chevron_only,
                &right_chevron_placeholder,
                60
            )),
            Reading::Unknown
        );

        let right_with_dialog = [
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            "›",
            "",
            "  GPT-6.2-Astra ultra · ~/src/demo · Side",
            "",
        ];
        assert_eq!(
            read(&join_side_by_side(&left_idle, &right_with_dialog, 72)),
            Reading::Unknown
        );
        assert_eq!(
            read(&join_side_by_side(&left_limited, &right_with_dialog, 96)),
            Reading::Unknown,
            "a limit must not close the other pane's approval"
        );
    }

    #[test]
    fn codex_limit_in_history_matches_read_at_width_in_split_side_panes() {
        let left_history_limit = [
            "• Finished the example build",
            "",
            "■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase",
            "more credits or try again at Dec 17th, 2026 8:30 AM.",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Main [default]",
            "  ← for agents · ? for shortcuts · ⌃/ for side",
        ];
        let right_idle = [
            "  Worked for 5s",
            "",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
            "",
        ];
        let split_main_limited = join_side_by_side(&left_history_limit, &right_idle, 96);
        assert_eq!(
            read_at_width(&split_main_limited, Some(150)),
            Reading::UsageLimit
        );
        assert!(codex_limit_in_history_at_width(
            &split_main_limited,
            Some(150)
        ));
        assert!(codex_limit_in_history(&split_main_limited));
        assert_eq!(
            codex_limit_notices_at_width(&split_main_limited, 150),
            [
                Some(CodexLimitNotice {
                    row: 2,
                    column: 0,
                    text: left_history_limit[2..4].join("\n"),
                }),
                None
            ]
        );

        // History limit in the side pane while Main is idle also matches.
        let left_idle = [
            "• All checks pass.",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Main [default]",
            "  ← for agents · ? for shortcuts · ⌃/ for side",
        ];
        let right_history_limit = [
            "■ You’ve hit your usage limit. Try again at 3:13 PM.",
            "",
            "›",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
            "",
        ];
        let split_side_limited = join_side_by_side(&left_idle, &right_history_limit, 60);
        assert_eq!(
            read_at_width(&split_side_limited, Some(120)),
            Reading::UsageLimit
        );
        assert!(codex_limit_in_history_at_width(
            &split_side_limited,
            Some(120)
        ));
        assert!(codex_limit_in_history(&split_side_limited));
        let mut inline = split_side_limited.clone();
        inline.insert(0, "Earlier output".to_owned());
        inline.push(String::new());
        assert_eq!(
            codex_limit_notices_at_width(&inline, 120),
            [
                None,
                Some(CodexLimitNotice {
                    row: 1,
                    column: 61,
                    text: right_history_limit[0].to_owned(),
                })
            ]
        );

        // Working, draft, or dialog in the other pane withholds both UsageLimit and history flag.
        let right_working = [
            "• Working (8s • esc to interrupt)",
            "",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
            "",
        ];
        let split_working = join_side_by_side(&left_history_limit, &right_working, 96);
        assert_eq!(read_at_width(&split_working, Some(150)), Reading::Working);
        assert!(!codex_limit_in_history_at_width(&split_working, Some(150)));

        let right_draft = [
            "  Worked for 5s",
            "",
            "",
            "",
            "",
            "» keep this draft",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
            "",
        ];
        let split_draft = join_side_by_side(&left_history_limit, &right_draft, 96);
        assert_eq!(read_at_width(&split_draft, Some(150)), Reading::Unknown);
        assert!(!codex_limit_in_history_at_width(&split_draft, Some(150)));

        let right_dialog = [
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            "",
            "",
            "›",
            "",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
            "",
        ];
        let split_dialog = join_side_by_side(&left_history_limit, &right_dialog, 96);
        assert_eq!(read_at_width(&split_dialog, Some(150)), Reading::Unknown);
        assert!(!codex_limit_in_history_at_width(&split_dialog, Some(150)));

        // Non-history limit indicators in either pane must return false for history-only check.
        let workspace_picker = [
            "  Usage limit reached",
            "  Request a limit increase from your owner to continue",
            "  using codex. Request increase?",
            "",
            "› 1. Yes (y)",
            "  2. No (default) (n)",
            "",
            "  enter select · esc back",
        ];
        let reserve_picker_pane = [
            "  You’re now using Luna, a faster model for simpler tasks.",
            "  Add credits or upgrade to continue using the most advanced models.",
            "",
            "› 1. Add credits",
            "  2. Upgrade",
            "  3. Continue with Luna Reserve",
            "",
            "  Press enter to confirm or esc to continue working",
        ];
        let advice_pane = [
            "  Approaching rate limits",
            "  Switch to gpt-6.2-mini for lower credit usage?",
            "",
            "› 1. Switch to gpt-6.2-mini",
            "  2. Keep current model",
            "  3. Keep current model (never show again)",
            "",
            "  enter select · esc back",
        ];
        let reserve_editor = [
            "• Finished.",
            "",
            "",
            "",
            "",
            "›",
            "",
            "  Luna Reserve default · ~/src/demo",
            "",
        ];
        for non_history in [
            workspace_picker.as_slice(),
            reserve_picker_pane.as_slice(),
            advice_pane.as_slice(),
            reserve_editor.as_slice(),
        ] {
            let split_right = join_side_by_side(&left_history_limit, non_history, 96);
            assert!(
                !codex_limit_in_history_at_width(&split_right, Some(180)),
                "{non_history:?}"
            );
            assert!(!codex_limit_in_history(&split_right), "{non_history:?}");

            let split_left = join_side_by_side(non_history, &right_history_limit, 72);
            assert!(
                !codex_limit_in_history_at_width(&split_left, Some(140)),
                "{non_history:?}"
            );
            assert!(!codex_limit_in_history(&split_left), "{non_history:?}");
        }

        // Narrow left pane with a wrapped model footer and a history limit parses with width.
        let narrow_rule = "─".repeat(44);
        let narrow_left = [
            "■ You’ve hit your usage limit. Try again at",
            "3:13 PM.",
            "",
            &narrow_rule,
            "» Ask Codex to do anything",
            &narrow_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            "  ← for agents · ? for shortcuts",
        ];
        let narrow_right = [
            "  Worked for 5s",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.3 Astra max · ~/work",
            "",
            "",
        ];
        let narrow_split = join_side_by_side(&narrow_left, &narrow_right, 44);
        assert_eq!(read_at_width(&narrow_split, Some(80)), Reading::UsageLimit);
        assert!(codex_limit_in_history_at_width(&narrow_split, Some(80)));
        assert!(codex_limit_in_history(&narrow_split));

        // Narrow right pane with a wrapped model footer and a history limit uses right_cols.
        let narrow_left_idle = [
            "• Done.",
            "",
            "",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.3 Astra max · ~/work",
            "  ← for agents · ? for shortcuts",
            "",
        ];
        let narrow_right_limited = [
            "■ You’ve hit your usage limit. Try again at",
            "3:13 PM.",
            "",
            &narrow_rule,
            "›",
            &narrow_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            "  ← for agents · ? for shortcuts",
        ];
        let narrow_right_split = join_side_by_side(&narrow_left_idle, &narrow_right_limited, 35);
        assert_eq!(
            read_at_width(&narrow_right_split, Some(80)),
            Reading::UsageLimit
        );
        assert!(codex_limit_in_history_at_width(
            &narrow_right_split,
            Some(80)
        ));
    }

    #[test]
    fn idle_wrapped_session_title_footer_parses_across_efforts_and_widths() {
        use crate::{CodexState, PromptEcho, ProviderKind, VtScreen, classify_codex, prompt_echo};

        let draw = |rows: &[&str], width: usize| {
            let mut screen = VtScreen::new(24, width, 0);
            screen.feed(rows.join("\r\n").as_bytes());
            screen
        };

        // Captured Codex 0.180.0 24x80 idle wrapped session title across efforts.
        let rule80 = "─".repeat(80);
        let warning_keys =
            "  ← for agents · ? for shortcuts                       ⚠ 1 warning · f2 to view";
        for effort in ["max", "ultra", "persistent"] {
            let model = format!(
                "  GPT-6.3 Astra {effort} · /Users/dev/work/codex-fixture/work · Fix rotation"
            );
            for keys in [warning_keys, "  ⚠ 1 warning · f2 to view"] {
                let idle_rows = [
                    "› Ask Codex to do anything",
                    &rule80,
                    &model,
                    "  reliability",
                    keys,
                ];
                let screen = draw(&idle_rows, 80);
                assert_eq!(
                    classify_codex(&screen),
                    CodexState::EmptyInputBox,
                    "{effort} {keys}"
                );
                assert!(
                    !crate::shows_draft(ProviderKind::Codex, &screen),
                    "{effort} {keys}"
                );
                assert_eq!(
                    crate::codex_editor_at_width(&screen.visible_lines(), Some(80)),
                    Some(CodexEditor::Empty),
                    "{effort} {keys}"
                );
                assert!(!codex_limit_in_history_at_width(
                    &screen.visible_lines(),
                    Some(80)
                ));

                // With a usage limit refusal above the empty editor.
                let limited_rows = [
                    "■ You’ve hit your usage limit. Try again at 3:13 PM.",
                    "",
                    "› Ask Codex to do anything",
                    &rule80,
                    &model,
                    "  reliability",
                    keys,
                ];
                let limited = draw(&limited_rows, 80);
                assert_eq!(
                    classify_codex(&limited),
                    CodexState::UsageLimitRefusal,
                    "{effort} {keys}"
                );
                assert_eq!(
                    crate::codex_editor_at_width(&limited.visible_lines(), Some(80)),
                    Some(CodexEditor::EmptyAtLimit),
                    "{effort} {keys}"
                );
                assert!(
                    codex_limit_in_history_at_width(&limited.visible_lines(), Some(80)),
                    "{effort} {keys}"
                );

                // A draft remains protected and matches prompt_echo.
                let draft_rows = [
                    "› keep my unsent draft",
                    &rule80,
                    &model,
                    "  reliability",
                    keys,
                ];
                let drafted = draw(&draft_rows, 80);
                assert_eq!(classify_codex(&drafted), CodexState::Unknown);
                assert!(
                    crate::shows_draft(ProviderKind::Codex, &drafted),
                    "{effort} {keys}"
                );
                assert_eq!(
                    crate::codex_editor_at_width(&drafted.visible_lines(), Some(80)),
                    Some(CodexEditor::Draft),
                    "{effort} {keys}"
                );
                assert_eq!(
                    prompt_echo(ProviderKind::Codex, &drafted, "keep my unsent draft"),
                    Some(PromptEcho::Complete),
                    "{effort} {keys}"
                );
            }
        }

        // Narrower width (24x64) idle wrapped title.
        let rule64 = "─".repeat(64);
        let narrow_idle = [
            "› Ask Codex to do anything",
            &rule64,
            "  GPT-6.3 Astra max · /Users/dev/work/demo · Fix rotation",
            "  reliability",
            "  ← for agents · ? for shortcuts",
        ];
        assert_eq!(
            classify_codex(&draw(&narrow_idle, 64)),
            CodexState::EmptyInputBox
        );

        // Wrapped path + `· <session-title>` continuation and 3-row wrapped footers.
        let wrapped_cases: [(&str, Vec<&str>); 4] = [
            (
                "wrapped path with title on row 2",
                vec![
                    "› Ask Codex to do anything",
                    &rule80,
                    "  GPT-6.3 Astra max · /Users/dev/work/codex-repro-workspace-fixture/crates/",
                    "  vapor-vt · Fix rotation reliability",
                    warning_keys,
                ],
            ),
            (
                "path on row 1 with leading separator title on row 2",
                vec![
                    "› Ask Codex to do anything",
                    &rule80,
                    "  GPT-6.3 Astra max · /Users/dev/work/codex-repro-workspace-fixture/vapor-vt",
                    "  · Fix rotation reliability",
                    "  ← for agents · ? for shortcuts",
                ],
            ),
            (
                "three-row wrapped title",
                vec![
                    "› Ask Codex to do anything",
                    &rule80,
                    "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                    "  reliability across narrow split terminal panes and wrapped model status",
                    "  footers",
                    "  ← for agents · ? for shortcuts",
                ],
            ),
            (
                "three-row wrapped path plus two-row title with warning footer",
                vec![
                    "› Ask Codex to do anything",
                    &rule80,
                    "  GPT-6.3 Astra max · /Users/dev/work/codex-repro-workspace-fixture/crates/",
                    "  vapor-vt · Fix rotation reliability across narrow split terminal status",
                    "  footers",
                    "  ⚠ 1 warning · f2 to view",
                ],
            ),
        ];
        for (label, rows) in wrapped_cases {
            let screen = draw(&rows, 80);
            assert_eq!(
                classify_codex(&screen),
                CodexState::EmptyInputBox,
                "{label}"
            );

            let mut limited_rows = vec!["■ You’ve hit your usage limit. Try again at 3:13 PM.", ""];
            limited_rows.extend_from_slice(&rows);
            let limited = draw(&limited_rows, 80);
            assert_eq!(
                classify_codex(&limited),
                CodexState::UsageLimitRefusal,
                "{label}"
            );
            assert!(
                codex_limit_in_history_at_width(&limited.visible_lines(), Some(80)),
                "{label}"
            );
        }

        // Negative cases: unwrapped short text or non-title rows stay Unknown.
        for bad in [
            vec![
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · ~/work · Fix",
                "  short junk line",
                "  ← for agents · ? for shortcuts",
            ],
            vec![
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                "  1. Approve",
                warning_keys,
            ],
            vec![
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                "  › draft text",
                warning_keys,
            ],
            vec![
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                "  reliability · Side",
                warning_keys,
            ],
            vec![
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                "  reliability",
            ],
        ] {
            assert_eq!(
                classify_codex(&draw(&bad, 80)),
                CodexState::Unknown,
                "{bad:?}"
            );
        }
        // A line wrapped for 80 cols does not match at 120 cols.
        let wide_check = [
            "› Ask Codex to do anything",
            &rule80,
            "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
            "  reliability",
            warning_keys,
        ];
        assert_eq!(
            read_at_width(&screen(&wide_check), Some(120)),
            Reading::Unknown
        );
    }

    #[test]
    fn codex_0180_exhausted_service_banner_above_editor_is_recognized() {
        use crate::{CodexState, classify_codex_lines};

        for banner in [
            "  Usage limit reached\n  Your included usage is exhausted. Choose an option below to continue.",
            "  Usage limit reached\n  Your included usage is exhausted.\n  Choose an option below to continue.\n\n› 1. Open usage settings\n  2. View usage\n\n  Press a number to choose · esc to dismiss · type to continue",
        ] {
            for editor in [RULED, PLAIN] {
                let shown = format!("{NOTICE}\n\n{banner}\n\n{editor}");
                let rows = lines(&shown);
                assert_eq!(
                    classify_codex_lines(&rows),
                    CodexState::UsageLimitRefusal,
                    "{shown}"
                );
                assert!(codex_limit_in_history(&rows), "{shown}");
                assert!(codex_limit_in_history_at_width(&rows, Some(80)), "{shown}");

                // Banner alone without a refusal above is not a usage limit.
                let banner_only = lines(&format!("{banner}\n\n{editor}"));
                assert_ne!(
                    classify_codex_lines(&banner_only),
                    CodexState::UsageLimitRefusal
                );
                assert!(!codex_limit_in_history(&banner_only));

                // A later turn fences off the notice above the banner.
                let fenced = lines(&format!("{NOTICE}\n• Done.\n{banner}\n\n{editor}"));
                assert_ne!(classify_codex_lines(&fenced), CodexState::UsageLimitRefusal);
                assert!(!codex_limit_in_history(&fenced));

                // A draft in the editor keeps the screen Unknown and history check false.
                let draft_editor = editor.replace("Ask Codex to do anything", "keep this");
                let drafted = lines(&format!("{NOTICE}\n\n{banner}\n\n{draft_editor}"));
                assert_eq!(classify_codex_lines(&drafted), CodexState::Unknown);
                assert!(!codex_limit_in_history(&drafted));
            }
        }
    }

    #[test]
    fn wrapped_main_badge_breaks_preserve_prompt_echo_and_reject_trailing_ellipsis() {
        use crate::{CodexState, PromptEcho, ProviderKind, VtScreen, classify_codex, prompt_echo};

        let draw = |text: &str, width: usize| {
            let mut screen = VtScreen::new(16, width, 0);
            screen.feed(text.as_bytes());
            screen
        };
        let rule = "─".repeat(60);
        let prompt = "Check the build";
        let keys = "  ← for agents · ? for shortcuts";

        for (first, last) in [
            (" · Test · Main", "[default]"),
            (" · Test ·", "Main [default]"),
            (" · Test", "· Main [default]"),
            (" ·", "Test · Main [default]"),
        ] {
            let idle = format!(
                "{rule}\r\n» Ask Codex to do anything\r\n{rule}\r\n  GPT-6 high · ~/work{first}\r\n  {last}\r\n{keys}"
            );
            assert_eq!(
                classify_codex(&draw(&idle, 60)),
                CodexState::EmptyInputBox,
                "{first} / {last}"
            );

            let drafted = idle.replace("Ask Codex to do anything", prompt);
            assert_eq!(
                prompt_echo(ProviderKind::Codex, &draw(&drafted, 60), prompt),
                Some(PromptEcho::Complete),
                "{first} / {last}"
            );

            // A badge with extra trailing words (even ending in an ellipsis) is never a footer.
            let trailing_ellipsis = format!(
                "{rule}\r\n» {prompt}\r\n{rule}\r\n  GPT-6 high · ~/work{first}\r\n  {last} extra…\r\n{keys}"
            );
            assert_eq!(
                prompt_echo(ProviderKind::Codex, &draw(&trailing_ellipsis, 60), prompt),
                None,
                "{first} / {last}"
            );
            let idle_ellipsis = trailing_ellipsis.replace(prompt, "Ask Codex to do anything");
            assert_eq!(
                classify_codex(&draw(&idle_ellipsis, 60)),
                CodexState::Unknown,
                "{first} / {last}"
            );
        }

        // An unfocused side tab whose question starts with "Main" still matches its own question.
        let left = [
            "• Done.",
            "",
            "",
            "",
            "",
            "» Vapor: Check the build.",
            "",
            "  GPT-6.3 Astra xhigh · ~/work · Test. · Main [default]",
            "  ⌃/ for side",
        ];
        let right = [
            " Main bui… ×                      +  ›",
            "",
            "› Main build check.",
            "",
            "• Done.",
            "›",
            "",
            "  GPT-6.3 Astra xhigh · ~/work · Main",
            "  build check.",
        ];
        let frame = join_side_by_side(&left, &right, 79).join("\r\n");
        assert_eq!(
            prompt_echo(
                ProviderKind::Codex,
                &draw(&frame, 120),
                "Vapor: Check the build."
            ),
            Some(PromptEcho::Complete)
        );
    }

    #[test]
    fn unwrapped_multi_row_main_badge_does_not_match_without_columns() {
        use crate::{CodexState, classify_codex_lines};

        let rule = "─".repeat(80);
        let shortcuts = "  ← for agents · ? for shortcuts";
        let continuations: [&[&str]; 6] = [
            &["  short line one", "  short line two · Main"],
            &[
                "  short line one",
                "  short line two",
                "  short three · Main",
            ],
            &[
                "  short line one",
                "  short line two",
                "  short line three",
                "  short four · Main",
            ],
            &["  short line one", "  short line two · Main [default]"],
            &["  short line one", "  short line two", "  · Main"],
            &["  short line one", "  short line two · Main", "  [default]"],
        ];

        for cont in continuations {
            for border in ["", rule.as_str()] {
                for footer in [None, Some(shortcuts)] {
                    let mut idle = vec![
                        "› Ask Codex to do anything",
                        border,
                        "  GPT-6.3 Astra max · ~/work · Fix",
                    ];
                    idle.extend_from_slice(cont);
                    if let Some(keys) = footer {
                        idle.push(keys);
                    }
                    let idle_rows = screen(&idle);
                    assert_eq!(
                        classify_codex_lines(&idle_rows),
                        CodexState::Unknown,
                        "{idle_rows:?}"
                    );
                    assert!(!codex_limit_in_history(&idle_rows), "{idle_rows:?}");
                    assert_eq!(
                        read_at_width(&idle_rows, Some(80)),
                        Reading::Unknown,
                        "{idle_rows:?}"
                    );

                    let mut limited =
                        vec!["■ You’ve hit your usage limit. Try again at 3:13 PM.", ""];
                    limited.extend_from_slice(&idle);
                    let limited_rows = screen(&limited);
                    assert_eq!(
                        classify_codex_lines(&limited_rows),
                        CodexState::Unknown,
                        "{limited_rows:?}"
                    );
                    assert!(!codex_limit_in_history(&limited_rows), "{limited_rows:?}");
                    assert!(
                        !codex_limit_in_history_at_width(&limited_rows, Some(80)),
                        "{limited_rows:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn shows_draft_preserves_width_in_split_side_panes_with_wrapped_titles() {
        use crate::{ProviderKind, VtScreen};

        let draw_split = |left: &[&str], right: &[&str]| {
            let mut screen = VtScreen::new(24, 80, 0);
            screen.feed(join_side_by_side(left, right, 35).join("\r\n").as_bytes());
            screen
        };

        let left_rule = "─".repeat(35);
        let right_rule = "─".repeat(44);
        let keys = "  ← for agents · ? for shortcuts";

        let left_idle = [
            "• Done.",
            "",
            &left_rule,
            "» Ask Codex to do anything",
            &left_rule,
            "  GPT-6.3 Astra max · ~/work · Fix",
            "  rotation",
            keys,
        ];
        let left_draft = [
            "• Done.",
            "",
            &left_rule,
            "» keep main draft",
            &left_rule,
            "  GPT-6.3 Astra max · ~/work · Fix",
            "  rotation",
            keys,
        ];
        let right_idle = [
            "  Worked for 5s",
            "",
            &right_rule,
            "›",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];
        let right_draft = [
            "  Worked for 5s",
            "",
            &right_rule,
            "› keep side draft",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];
        let right_working = [
            "• Working (6s • esc to interrupt)",
            "",
            &right_rule,
            "›",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];

        assert!(!crate::shows_draft(
            ProviderKind::Codex,
            &draw_split(&left_idle, &right_idle)
        ));
        assert!(crate::shows_draft(
            ProviderKind::Codex,
            &draw_split(&left_idle, &right_draft)
        ));
        assert!(crate::shows_draft(
            ProviderKind::Codex,
            &draw_split(&left_draft, &right_idle)
        ));
        assert!(!crate::shows_draft(
            ProviderKind::Codex,
            &draw_split(&left_draft, &right_working)
        ));
    }

    #[test]
    fn working_wrapped_footer_checks_dialog_at_width() {
        use crate::{ProviderKind, VtScreen, has_empty_working_composer};

        let draw_bottom = |rows: &[&str]| {
            let mut screen = VtScreen::new(rows.len(), 80, 0);
            screen.feed(rows.join("\r\n").as_bytes());
            screen
        };

        let rule80 = "─".repeat(80);
        // The wrapped title mentions "Enter to confirm", which must not look like a dialog
        // above the composer when `pane_has_dialog_at_width` resolves the editor row at width 80.
        let working = [
            "• Ran cargo test",
            "• Working (6s • esc to interrupt)",
            &rule80,
            "› Ask Codex to do anything",
            &rule80,
            "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix Enter to confirm",
            "  handling",
            "  ← for agents · ? for shortcuts",
        ];
        assert!(has_empty_working_composer(
            ProviderKind::Codex,
            &draw_bottom(&working)
        ));

        // A live dialog above the composer still blocks `has_empty_working_composer`.
        let with_dialog = [
            "• Working (6s • esc to interrupt)",
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            &rule80,
            "› Ask Codex to do anything",
            &rule80,
            "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix Enter to confirm",
            "  handling",
            "  ← for agents · ? for shortcuts",
        ];
        assert!(!has_empty_working_composer(
            ProviderKind::Codex,
            &draw_bottom(&with_dialog)
        ));

        // Split side pane: Main working with a wrapped footer mentioning "[y/n]" stays valid,
        // while a dialog above Main's composer still blocks it.
        let left_rule = "─".repeat(35);
        let right_rule = "─".repeat(44);
        let keys = "  ← for agents · ? for shortcuts";
        let left_working = [
            "• Ran cargo test",
            "• Working (6s • esc to interrupt)",
            &left_rule,
            "» Ask Codex to do anything",
            &left_rule,
            "  GPT-6.3 Astra max · ~ · Fix [y/n]",
            "  handling",
            keys,
        ];
        let right_idle = [
            "  Worked for 5s",
            "",
            &right_rule,
            "›",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];
        let split_working = join_side_by_side(&left_working, &right_idle, 35);
        let mut split_screen = VtScreen::new(split_working.len(), 80, 0);
        split_screen.feed(split_working.join("\r\n").as_bytes());
        assert!(has_empty_working_composer(
            ProviderKind::Codex,
            &split_screen
        ));

        let left_with_dialog = [
            "• Working (6s • esc to interrupt)",
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            &left_rule,
            "» Ask Codex to do anything",
            &left_rule,
            "  GPT-6.3 Astra max · ~ · Fix [y/n]",
            "  handling",
            keys,
        ];
        let right_idle_tall = [
            "  Worked for 5s",
            "",
            "",
            "",
            &right_rule,
            "›",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];
        let split_dialog = join_side_by_side(&left_with_dialog, &right_idle_tall, 35);
        let mut split_dialog_screen = VtScreen::new(split_dialog.len(), 80, 0);
        split_dialog_screen.feed(split_dialog.join("\r\n").as_bytes());
        assert!(!has_empty_working_composer(
            ProviderKind::Codex,
            &split_dialog_screen
        ));
    }

    #[test]
    fn codex_logo_frame_preserves_width_on_wrapped_session_titles() {
        let rule80 = "─".repeat(80);
        let draw = |logo: &str| {
            let mut screen = crate::VtScreen::new(24, 80, 0);
            let rows = [
                logo,
                "",
                "› Ask Codex to do anything",
                &rule80,
                "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix rotation",
                "  reliability",
                "  ← for agents · ? for shortcuts",
            ];
            screen.feed(rows.join("\r\n").as_bytes());
            codex_logo_frame(&screen)
        };
        let first = draw("  ⣀⣤⣶⣿");
        assert!(first.is_some());
        assert_eq!(first, draw("  ⣿⠿⠋⠉"));
    }

    #[test]
    fn codex_editor_at_width_reads_wrapped_titles_and_rejects_dialogs_and_splits() {
        let rule80 = "─".repeat(80);
        let title_with_dialog_words = [
            "• Done.",
            &rule80,
            "› Ask Codex to do anything",
            &rule80,
            "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix Enter to confirm",
            "  handling",
            "  ← for agents · ? for shortcuts",
        ];
        let rows = screen(&title_with_dialog_words);
        assert_eq!(codex_editor(&rows), None);
        assert_eq!(
            crate::codex_editor_at_width(&rows, Some(80)),
            Some(CodexEditor::Empty)
        );
        assert_eq!(crate::codex_editor_at_width(&rows, Some(120)), None);

        let with_dialog = [
            "Approve command?",
            "› 1. Yes",
            "  2. No",
            &rule80,
            "› Ask Codex to do anything",
            &rule80,
            "  GPT-6.3 Astra max · /Users/dev/work/codex-fixture/work · Fix Enter to confirm",
            "  handling",
            "  ← for agents · ? for shortcuts",
        ];
        assert_eq!(
            crate::codex_editor_at_width(&screen(&with_dialog), Some(80)),
            None
        );

        let left_rule = "─".repeat(35);
        let right_rule = "─".repeat(44);
        let keys = "  ← for agents · ? for shortcuts";
        let left_idle = [
            "• Done.",
            "",
            &left_rule,
            "» Ask Codex to do anything",
            &left_rule,
            "  GPT-6.3 Astra max · ~/work · Fix",
            "  rotation",
            keys,
        ];
        let right_idle = [
            "  Worked for 5s",
            "",
            &right_rule,
            "›",
            &right_rule,
            "  GPT-6.3 Astra max · ~/work · Fix rotation",
            "  reliability",
            keys,
        ];
        let split = join_side_by_side(&left_idle, &right_idle, 35);
        assert_eq!(crate::codex_editor_at_width(&split, Some(80)), None);
    }
}
