#![allow(unexpected_cfgs)]
// Kani sets cfg(kani).
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Row helpers shared by the provider screen readers.
//!
//! The readers work on the screen's rows as text. Nothing here searches a screen for a
//! phrase: every helper answers a question about one row, and the readers decide which rows
//! are the client's own by where they sit.

use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

/// Where a character goes in its row, as the clients count when they wrap their text and name
/// a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// It has one column of its own, or two if it is wide.
    Own(usize),
    /// It belongs to the character before it, which gets this many more columns.
    Joins(usize),
    /// It takes no column, and no character stands before it.
    Nowhere,
}

/// The last character with columns of its own, and what joined it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cluster {
    base: Option<char>,
    columns: usize,
    /// A joiner came last. An emoji after it is drawn into the same columns.
    joiner: bool,
}

impl Cluster {
    /// A character of ASCII takes one column.
    pub(crate) const fn ascii(base: Option<char>) -> Self {
        Self {
            base,
            columns: 1,
            joiner: false,
        }
    }

    /// Adds the next character of a row. Also tells how many columns more or fewer another
    /// program can give it.
    pub(crate) fn add(&mut self, ch: char) -> (Place, usize) {
        let emoji = |ch: char| {
            matches!(
                ch,
                '\u{2194}'..='\u{21aa}'
                    | '\u{2300}'..='\u{23ff}'
                    | '\u{25aa}'..='\u{27bf}'
                    | '\u{2b05}'..='\u{2b55}'
                    | '\u{1f000}'..='\u{1faff}'
            )
        };
        let own = match ch {
            // The sign for bytes that are no text comes after a single byte, too.
            '\0'..='\x7f' | '\u{fffd}' => 1,
            _ => by_table(|| ch.width().unwrap_or(1)).min(2),
        };
        let joined = std::mem::replace(&mut self.joiner, ch == '\u{200d}') && emoji(ch);
        let more = match self.base {
            // Joined emoji are drawn as one.
            Some(base) if joined && self.columns == 2 && emoji(base) => Some(0),
            // The selector makes an emoji of a sign, and a skin tone colors the emoji before it.
            Some(base) if matches!(ch, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}') => {
                let both = by_table(|| String::from_iter([base, ch]).width());
                (both <= 2).then(|| both.saturating_sub(self.columns))
            }
            Some(_) if own == 0 => Some(0),
            _ => None,
        };
        let slack = slack(ch).max(usize::from(joined && more.is_none()));
        let Some(more) = more else {
            if own == 0 {
                return (Place::Nowhere, slack.max(1));
            }
            (self.base, self.columns) = (Some(ch), own);
            return (Place::Own(own), slack);
        };
        self.columns += more;
        if ch == '\u{200b}' {
            // Antigravity sets joined emoji apart with this space, which takes no column.
            *self = Self::default();
        }
        (Place::Joins(more), slack)
    }
}

/// What Unicode's tables say about a width. The verifier can't follow them, so it tries every
/// answer.
fn by_table(width: impl FnOnce() -> usize) -> usize {
    #[cfg(kani)]
    let width = kani::any::<usize>;
    width()
}

/// How many columns more or fewer than here a program can give to `ch`. It can have no width by
/// itself, belong to a script whose letters and marks join in many ways, or be a newer emoji
/// than some programs know.
const fn slack(ch: char) -> usize {
    match ch as u32 {
        0x2E3A..=0x2E3B | 0x302E..=0x302F | 0x3164 => 3,
        0x80..=0x9F
        | 0xAD
        | 0x483..=0x489
        | 0x591..=0x5C7
        | 0x600..=0x61C
        | 0x64B..=0x65F
        | 0x670
        | 0x6D6..=0x6ED
        | 0x70F
        | 0x711
        | 0x730..=0x74A
        | 0x7A6..=0x7B0
        | 0x7EB..=0x7F3
        | 0x816..=0x85B
        | 0x870..=0xDFF
        | 0xE31..=0xE3A
        | 0xE47..=0xE4E
        | 0xEB1..=0xEBC
        | 0xEC8..=0xECE
        | 0xF00..=0x109F
        | 0x115F..=0x11FF
        | 0x1700..=0x1CFF
        | 0x2028..=0x202E
        | 0x2060..=0x206F
        | 0x2630..=0x2637
        | 0x268A..=0x268F
        | 0x2D7F
        | 0x302A..=0x302D
        | 0x3099..=0x309A
        | 0x31E4..=0x31E5
        | 0x4DC0..=0x4DFF
        | 0xA800..=0xABFF
        | 0xD7B0..=0xD7FF
        | 0xE000..=0xF8FF
        | 0xFDFD
        | 0xFE00..=0xFE0E
        | 0xFEFF
        | 0xFF9E..=0xFFA0
        | 0xFFF0..=0xFFFB
        | 0x1_0000..=0x1_EFFF
        | 0x1_F6D8
        | 0x1_FA89..=0x1_FA8F
        | 0x1_FABE
        | 0x1_FAC6..=0x1_FACD
        | 0x1_FADC..=0x1_FADF
        | 0x1_FAE9..=0x1_FAEF
        | 0xE_0000.. => 1,
        _ => 0,
    }
}

/// The columns that `text` takes, and how many more another program can give it.
fn measure(text: &str) -> (usize, usize) {
    let mut cluster = Cluster::default();
    text.chars().fold((0, 0), |(columns, more), ch| {
        let (place, slack) = cluster.add(ch);
        let own = match place {
            Place::Own(own) | Place::Joins(own) => own,
            Place::Nowhere => 0,
        };
        (columns + own, more + slack)
    })
}

/// The columns `text` takes as the client measured it when it wrapped its rows.
pub(crate) fn text_width(text: &str) -> usize {
    measure(text).0
}

/// The furthest column `text` can reach, for a check whether it fills its row.
pub(crate) fn reach(text: &str) -> usize {
    let (columns, more) = measure(text);
    columns + more
}

/// Leading spaces of a row.
pub(crate) fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

pub(crate) fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether a row has something in its first column.
pub(crate) fn at_left_edge(line: &str) -> bool {
    line.starts_with(|ch: char| !ch.is_whitespace())
}

/// Normalizes purely typographic character variants that CLIs drift between across releases:
/// ASCII case, no-break space (`\u{a0}` -> `' '`), curly apostrophes (`’`, `‘`, `ʼ` -> `'`),
/// and curly double quotes (`“`, `”` -> `"`). Codex draws the Control key as `⌃` on a Mac and as
/// `^` on Linux.
/// Non-ASCII letters (such as Cyrillic lookalikes) are left untouched so homoglyphs never match.
#[inline]
pub(crate) const fn norm_char(c: char) -> char {
    match c {
        '\u{a0}' => ' ',
        '’' | '‘' | 'ʼ' => '\'',
        '“' | '”' => '"',
        '⌃' => '^',
        _ => c.to_ascii_lowercase(),
    }
}

/// Glyphs CLIs use to separate shortcut clauses in a footer hint or status row.
/// Vertical box borders (`│`, `┃`, `║`) are intentionally excluded.
#[inline]
pub(crate) const fn is_hint_separator(c: char) -> bool {
    matches!(c, '·' | '•' | '|' | '∙' | '⋅')
}

/// Normalizes a character inside a key-hint or status footer, collapsing separator glyphs to `'·'`.
#[inline]
pub(crate) const fn norm_hint_char(c: char) -> char {
    if is_hint_separator(c) {
        '·'
    } else {
        norm_char(c)
    }
}

/// Whether `hay` contains `needle`, ignoring ASCII case. Allocation-free:
/// the classifiers run on every output chunk.
pub(crate) fn contains_ci(hay: &str, needle: &str) -> bool {
    let (hay, needle) = (hay.as_bytes(), needle.as_bytes());
    needle.is_empty()
        || hay
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Strips `prefix` from `text`, ignoring ASCII case. Allocation-free and UTF-8 boundary safe.
pub(crate) fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    (text.is_char_boundary(len)
        && text
            .as_bytes()
            .get(..len)
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes())))
    .then(|| &text[len..])
}

/// Whether `text` starts with `prefix`, ignoring ASCII case. Allocation-free.
pub(crate) fn starts_with_ci(text: &str, prefix: &str) -> bool {
    strip_prefix_ci(text, prefix).is_some()
}

/// Strips `suffix` from `text`, ignoring ASCII case. Allocation-free and UTF-8 boundary safe.
pub(crate) fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    (text.is_char_boundary(start)
        && text.as_bytes()[start..].eq_ignore_ascii_case(suffix.as_bytes()))
    .then(|| &text[..start])
}

/// Whether `text` ends with `suffix`, ignoring ASCII case. Allocation-free.
pub(crate) fn ends_with_ci(text: &str, suffix: &str) -> bool {
    strip_suffix_ci(text, suffix).is_some()
}

/// Splits `text` on the first occurrence of `needle`, ignoring ASCII case.
/// Allocation-free; preserves the original casing of both returned slices.
pub(crate) fn split_once_ci<'a>(text: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    if needle.is_empty() {
        return Some(("", text));
    }
    let needle_bytes = needle.as_bytes();
    for (idx, _) in text.char_indices() {
        let end = idx + needle_bytes.len();
        if end > text.len() {
            break;
        }
        if text.is_char_boundary(end)
            && text.as_bytes()[idx..end].eq_ignore_ascii_case(needle_bytes)
        {
            return Some((&text[..idx], &text[end..]));
        }
    }
    None
}

/// Whether `a` and `b` match after typographic normalization (`norm_char`). Allocation-free.
pub(crate) fn eq_norm_str(a: &str, b: &str) -> bool {
    a.chars().map(norm_char).eq(b.chars().map(norm_char))
}

/// Whether `text` and `expected` have the same whitespace-separated words after typographic
/// normalization. Allocation-free.
pub(crate) fn eq_norm_words(text: &str, expected: &str) -> bool {
    eq_norm_words_iter(text.split_whitespace(), expected)
}

/// Whether `words` matches `expected`'s whitespace-separated words after typographic
/// normalization. Allocation-free.
pub(crate) fn eq_norm_words_iter<'a>(
    mut words: impl Iterator<Item = &'a str>,
    expected: &str,
) -> bool {
    let mut want = expected.split_whitespace();
    loop {
        match (words.next(), want.next()) {
            (Some(a), Some(b)) if eq_norm_str(a, b) => continue,
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Strips `prefix` from `text` char-by-char using `norm_char`. Allocation-free and safe across
/// differing byte lengths (e.g. curly `’` vs straight `'`).
pub(crate) fn strip_prefix_norm<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices();
    for want in prefix.chars() {
        let (_, got) = text_chars.next()?;
        if norm_char(got) != norm_char(want) {
            return None;
        }
    }
    let rest_start = text_chars.next().map_or(text.len(), |(idx, _)| idx);
    Some(&text[rest_start..])
}

/// Strips `suffix` from `text` char-by-char from the right using `norm_char`. Allocation-free.
pub(crate) fn strip_suffix_norm<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices().rev();
    let mut cut = text.len();
    for want in suffix.chars().rev() {
        let (idx, got) = text_chars.next()?;
        if norm_char(got) != norm_char(want) {
            return None;
        }
        cut = idx;
    }
    Some(&text[..cut])
}

/// Splits `text` on the first occurrence of `needle` under `norm_char`. Allocation-free.
pub(crate) fn split_once_norm<'a>(text: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    if needle.is_empty() {
        return Some(("", text));
    }
    for (idx, _) in text.char_indices() {
        if let Some(after) = strip_prefix_norm(&text[idx..], needle) {
            return Some((&text[..idx], after));
        }
    }
    None
}

/// Strips a normalized multi-word prefix from `text`, allowing any whitespace between words.
/// Requires a word boundary after the last word unless `expected_prefix` ends with punctuation.
/// Returns the remaining original slice of `text` immediately after the last matched word.
pub(crate) fn strip_prefix_norm_words<'a>(text: &'a str, expected_prefix: &str) -> Option<&'a str> {
    let mut rest = text;
    let mut last_word_ends_alnum = false;
    let mut matched_any = false;
    for want in expected_prefix.split_whitespace() {
        rest = rest.trim_start();
        rest = strip_prefix_norm(rest, want)?;
        last_word_ends_alnum = want.chars().next_back().is_some_and(char::is_alphanumeric);
        matched_any = true;
    }
    if !matched_any {
        return Some(text);
    }
    if last_word_ends_alnum
        && let Some(next) = rest.chars().next()
        && next.is_alphanumeric()
    {
        return None;
    }
    Some(rest)
}

/// Whether the non-whitespace characters of `rows` equal `expected`'s non-whitespace characters
/// under `norm_char`. Allocation-free; tolerates arbitrary terminal line wrapping.
pub(crate) fn eq_norm_compact_rows<S: AsRef<str>>(rows: &[S], expected: &str) -> bool {
    rows.iter()
        .flat_map(|row| row.as_ref().chars())
        .filter(|c| !c.is_whitespace())
        .map(norm_char)
        .eq(expected
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(norm_char))
}

/// Whether the non-whitespace characters of `rows` equal `expected`'s non-whitespace characters
/// under `norm_hint_char` (normalizing ASCII case, quotes, and hint separators `·`/`•`/`|`).
/// Allocation-free.
pub(crate) fn eq_norm_hint_rows<S: AsRef<str>>(rows: &[S], expected: &str) -> bool {
    rows.iter()
        .flat_map(|row| row.as_ref().chars())
        .filter(|c| !c.is_whitespace())
        .map(norm_hint_char)
        .eq(expected
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(norm_hint_char))
}

/// Splits a hint or footer row into trimmed non-empty clauses separated by `is_hint_separator`.
pub(crate) fn hint_clauses(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_hint_separator)
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
}

/// Whether `text` consists of exactly `expected` shortcut clauses separated by `is_hint_separator`,
/// compared with `eq_norm_words`. Allocation-free.
pub(crate) fn hint_eq_clauses(text: &str, expected: &[&str]) -> bool {
    let mut got = hint_clauses(text);
    for want in expected {
        let Some(clause) = got.next() else {
            return false;
        };
        if !eq_norm_words(clause, want) {
            return false;
        }
    }
    got.next().is_none()
}

/// Whether `text`'s leading shortcut clauses (separated by `is_hint_separator`) match `expected`
/// via `eq_norm_words`. Allocation-free.
pub(crate) fn hint_starts_with_clauses(text: &str, expected: &[&str]) -> bool {
    let mut got = hint_clauses(text);
    for want in expected {
        let Some(clause) = got.next() else {
            return false;
        };
        if !eq_norm_words(clause, want) {
            return false;
        }
    }
    true
}

/// Splits `text` on the first `is_hint_separator`.
pub(crate) fn split_once_hint_sep(text: &str) -> Option<(&str, &str)> {
    text.split_once(is_hint_separator)
}

/// A row without the vertical edges of a box drawn around it.
pub(crate) fn strip_box_frame(line: &str) -> &str {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix(['│', '┃']) {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_suffix(['│', '┃']) {
        s = rest.trim_end();
    }
    s
}

/// Whether `row` is a rule as wide as `rule` with the session's title set into it, as Claude
/// Code draws it: `──────── Dinner plans ─`. A long title leaves only the last dash. Programs
/// disagree about the width of some symbols, so each one in the title may be off by a column.
pub(crate) fn is_title_rule(row: &str, rule: &str) -> bool {
    let row = row.trim_end();
    let odd = row
        .chars()
        .filter(|c| !c.is_ascii() && !matches!(c, '─' | '…'))
        .count();
    row.strip_suffix(" ─")
        .is_some_and(|title| !title.trim_matches(['─', ' ']).is_empty())
        && text_width(row).abs_diff(text_width(rule.trim_end())) <= odd
}

/// The client repeats one character from the first column across the dialog.
pub(crate) fn is_frame_rule(line: &str, glyph: char) -> bool {
    line.chars().count() >= 8 && line.chars().all(|c| c == glyph)
}

/// The rule over a panel of Claude Code's full-screen renderer. Near its right end it can offer to
/// paste back a draft that the person deleted. Those words take most of a narrow terminal's rule.
pub(crate) fn is_panel_rule(row: &str) -> bool {
    row.starts_with('▔') && row.chars().count() >= 8
}

/// `lines` without the title rule that Claude Code's classic renderer leaves directly under a
/// dialog, as the screen's last row. It is the top of the editor that the dialog replaces, so
/// it says nothing about the dialog. When the dialog's own rules are off the screen, any row
/// in the shape of a title rule counts.
pub(crate) fn above_title_rule(lines: &[String]) -> &[String] {
    let Some(last) = lines.iter().rposition(|row| !is_blank(row)) else {
        return lines;
    };
    let above = &lines[..last];
    let rule = above
        .iter()
        .rev()
        .find(|row| {
            ['─', '▔', '╌']
                .iter()
                .any(|glyph| is_frame_rule(row.trim_end(), *glyph))
        })
        .unwrap_or(&lines[last]);
    if above.last().is_some_and(|row| !is_blank(row)) && is_title_rule(&lines[last], rule) {
        above
    } else {
        lines
    }
}

/// A row of rules and box corners only.
pub(crate) fn is_decorative(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed.chars().all(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '─' | '━'
                        | '═'
                        | '▔'
                        | '▁'
                        | '┌'
                        | '┐'
                        | '└'
                        | '┘'
                        | '│'
                        | '╭'
                        | '╮'
                        | '╰'
                        | '╯'
                        | '├'
                        | '┤'
                        | '┬'
                        | '┴'
                        | '┼'
                        | '-'
                )
        })
}

/// A row read as one choice of a menu.
pub(crate) struct MenuOption<'a> {
    /// The number the choice carries, `1. Label` or `[1] Label`.
    pub digit: Option<usize>,
    pub label: &'a str,
}

/// The headings of the dialogs a client asks with. A heading is never one of its choices.
fn is_dialog_heading(line: &str) -> bool {
    const HEADINGS: [&str; 8] = [
        "do you trust the files in this folder",
        "do you trust this directory",
        "trust this directory",
        "quick safety check: is this a project you trust",
        "do you want to proceed",
        "approve command",
        "allow this action",
        "would you like to run the following command",
    ];
    let line = line.trim_end_matches(['?', ':']);
    HEADINGS
        .iter()
        .any(|heading| line.eq_ignore_ascii_case(heading))
}

/// A row that reads as a menu choice: an optional pointer, then a number or a label that
/// opens the way a dialog's choices do. `row` has no box frame around it.
pub(crate) fn menu_option(row: &str) -> Option<MenuOption<'_>> {
    if row.ends_with(['?', ':']) && is_dialog_heading(row) {
        return None;
    }
    let mut rest = row.trim();
    if let Some(after) = rest.strip_prefix(['❯', '›', '>', '•', '→']) {
        rest = after.trim_start();
        if rest.is_empty() {
            return None;
        }
    }
    let mut digit = None;
    if let Some((number, label)) = rest.split_once(". ")
        && number.len() == 1
        && let Some(n) = number.chars().next().and_then(|c| c.to_digit(10))
        && n >= 1
    {
        digit = Some(n as usize);
        rest = label.trim();
    } else if let Some((number, label)) = rest
        .strip_prefix('[')
        .and_then(|inner| inner.split_once(']'))
        && number.len() == 1
        && let Some(n) = number.chars().next().and_then(|c| c.to_digit(10))
        && n >= 1
    {
        digit = Some(n as usize);
        rest = label.trim();
    }
    let first_word = rest
        .split(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or_default();
    let opens_like_a_choice = digit.is_some()
        || ["yes", "no", "allow", "deny", "approve", "reject"]
            .iter()
            .any(|word| first_word.eq_ignore_ascii_case(word))
        || [
            "stop and wait",
            "switch to usage",
            "buy extra",
            "upgrade plan",
        ]
        .iter()
        .any(|opening| starts_with_ci(rest, opening));
    opens_like_a_choice.then_some(MenuOption { digit, label: rest })
}

/// Forms and composer footers must agree on which keys answer a question.
pub(crate) fn enter_answers(key: &str, verb: &str) -> bool {
    const ENTER: [&str; 19] = [
        "confirm", "select", "submit", "continue", "accept", "choose", "approve", "allow", "open",
        "start", "session", "save", "apply", "proceed", "go", "close", "dismiss", "exit", "retry",
    ];
    ["enter", "return", "⏎", "↵"]
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
        && ENTER.iter().any(|name| verb.eq_ignore_ascii_case(name))
}

/// A dialog hint can also be in a second column after an ordinary shortcut.
pub(crate) fn is_dialog_hint(line: &str) -> bool {
    if contains_ci(line, "[y/n]") || contains_ci(line, "(y/n)") {
        return true;
    }
    hint_clauses(strip_box_frame(line)).any(|clause| {
        // A key can be drawn as [Enter], (Return), or a boxed arrow.
        // Keep the Enter glyphs when separating words from punctuation.
        let mut words = clause
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '⏎' | '↵'))
            .filter(|word| !word.is_empty());
        while let Some(key) = words.next() {
            let mut rest = words.clone().peekable();
            rest.next_if(|word| word.eq_ignore_ascii_case("to"));
            let Some(verb) = rest.next() else { break };
            if enter_answers(key, verb)
                || (key.eq_ignore_ascii_case("esc") && verb.eq_ignore_ascii_case("cancel"))
            {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded: Codex and Claude Code print the first form of an emoji. Antigravity drops the
    // selector and sets joined emoji apart.
    #[test]
    fn text_is_as_wide_as_the_clients_count_it() {
        for (text, columns) in [
            ("abc", 3),
            ("⏺ ❯ ─ ✓ “a” …", 13),
            ("日本", 4),
            ("ｱ、", 3),
            ("e\u{301}a\u{200c}b", 3),
            ("✅🥱", 4),
            ("❤\u{fe0f}⚠\u{fe0f}", 4),
            ("❤⚠", 2),
            ("✅\u{fe0f}", 2),
            ("1\u{fe0f}\u{20e3}", 2),
            ("1\u{20e3}", 1),
            ("🇯🇵", 2),
            ("👍🏽✌🏽", 4),
            ("👍\u{200b}🏽", 4),
            ("a🏽", 3),
            ("👨\u{200d}👩\u{200d}👧", 2),
            ("👨\u{200d}\u{200b}👩\u{200d}\u{200b}👧", 6),
            ("❤\u{fe0f}\u{200d}🔥🕵🏽\u{200d}♀\u{fe0f}", 4),
            ("✅\u{200d}a", 3),
        ] {
            assert_eq!(text_width(text), columns, "{text:?}");
            assert_eq!(reach(text), columns, "{text:?}");
        }
        assert_eq!(indent("   x "), 3);
    }

    #[test]
    fn a_disputed_width_reaches_further_than_the_text() {
        for (text, columns) in [
            ("🫩", 1),
            ("\u{ad}", 0),
            ("\u{301}", 0),
            ("क\u{94d}ष", 2),
            ("ก\u{e48}", 1),
            ("ש\u{5c1}", 1),
            ("س\u{651}", 1),
            ("❤\u{200d}🔥", 3),
            ("⌚\u{fe0e}", 2),
            ("\u{17d8}", 2),
        ] {
            assert_eq!(text_width(text), columns, "{text:?}");
            assert!(reach(text) > columns, "{text:?}");
        }
    }

    #[test]
    fn case_is_ignored_without_allocating() {
        assert!(contains_ci(
            "Press ESC to Interrupt now",
            "esc to interrupt"
        ));
        assert!(!contains_ci("esc to", "esc to interrupt"));
        assert!(contains_ci("anything", ""));
        assert!(starts_with_ci("GPT-6 high", "gpt-"));
        assert!(!starts_with_ci("GP", "gpt-"));
        // A prefix that would end inside a multi-byte character is not a match.
        assert!(!starts_with_ci("gp…", "gpt-"));
        assert!(ends_with_ci(
            "Enter to confirm · Esc to cancel",
            "enter to confirm · esc to cancel"
        ));
        assert!(ends_with_ci("Enter to confirm · Esc to cancel", "cancel"));
        assert!(!ends_with_ci("Enter to confirm · Esc to cancel", "esc"));
        // A suffix that would start inside a multi-byte character is not a match.
        assert!(!ends_with_ci("a·b", "b·b"));
    }

    #[test]
    fn menu_choices_are_numbered_or_open_like_an_answer() {
        assert_eq!(menu_option("❯ 1. Yes").and_then(|o| o.digit), Some(1));
        assert_eq!(
            menu_option("  2. No, exit").map(|o| o.label),
            Some("No, exit")
        );
        assert_eq!(menu_option("[3] Deny").and_then(|o| o.digit), Some(3));
        assert!(menu_option("Allow once").is_some());
        assert!(menu_option("Stop and wait").is_some());
        assert!(menu_option("Approve command?").is_none());
        assert!(menu_option("An ordinary sentence.").is_none());
        assert!(menu_option("❯").is_none());
        assert!(menu_option("10. Tenth").is_none());
        assert!(menu_option("0. Dismiss").is_none());
    }

    #[test]
    fn frames_and_rules_are_not_text() {
        assert_eq!(strip_box_frame("│ ❯ │"), "❯");
        assert_eq!(strip_box_frame("  plain  "), "plain");
        assert!(is_decorative("╭────────╮"));
        assert!(is_decorative("────────"));
        assert!(!is_decorative("── title ──"));
        assert!(!is_decorative(""));
    }

    #[test]
    fn typographic_normalization_handles_drift_without_folding_homoglyphs() {
        assert!(eq_norm_words(
            "You’ve  hit\u{a0}your usage limit",
            "You've hit your usage limit"
        ));
        assert!(eq_norm_words(
            "try “fix lint errors”",
            "Try \"fix lint errors\""
        ));
        // Cyrillic 'а' (U+0430) must never match ASCII 'a'.
        assert!(!eq_norm_words(
            "Yеs, I trust this folder",
            "Yes, I trust this folder"
        ));
        assert_eq!(
            strip_prefix_norm("You’ve hit your Opus limit", "you've hit your "),
            Some("Opus limit")
        );
        assert_eq!(
            strip_suffix_norm("access to “example.com”?", "\"?"),
            Some("access to “example.com")
        );
        assert_eq!(
            split_once_ci("You've HIT YOUR Opus Limit", "hit your "),
            Some(("You've ", "Opus Limit"))
        );
        assert_eq!(
            strip_prefix_norm_words(
                "  wait here,  then continue   automatically at 10pm",
                "Wait here, then continue automatically"
            ),
            Some(" at 10pm")
        );
        // Word boundary check prevents prefix matching inside a longer word.
        assert_eq!(
            strip_prefix_norm_words(
                "Wait here, then continue automaticallyx",
                "Wait here, then continue automatically"
            ),
            None
        );
    }

    #[test]
    fn hint_matchers_tolerate_separators_casing_and_wrapping() {
        for sep in ["·", "•", "|", "∙", "⋅"] {
            let line = format!("Enter to confirm {sep} Esc to cancel");
            assert!(hint_eq_clauses(
                &line,
                &["enter to confirm", "esc to cancel"]
            ));
            assert!(eq_norm_hint_rows(
                &[line.as_str()],
                "Enter to confirm · Esc to cancel"
            ));
        }
        assert!(eq_norm_hint_rows(
            &["  enter to confirm • esc to", "  cancel"],
            "Enter to confirm · Esc to cancel"
        ));
        // Vertical box borders are not hint separators.
        assert!(!hint_eq_clauses(
            "Enter to confirm │ Esc to cancel",
            &["enter to confirm", "esc to cancel"]
        ));
        assert!(!hint_eq_clauses(
            "enter to confirm · esc to cancel · extra",
            &["enter to confirm", "esc to cancel"]
        ));
        assert!(hint_starts_with_clauses(
            "↑/↓ navigate • tab amend | ctrl+g edit",
            &["↑/↓ navigate", "tab amend"]
        ));
    }
}
