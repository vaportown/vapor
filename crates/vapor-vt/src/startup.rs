// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [approvals.judge] First-run screens with a way forward that keeps the
//! current settings. Read the whole page. Both a theme preview and a
//! sign-in picker can say "press enter to continue".

use crate::rows::{
    ends_with_ci, eq_norm_compact_rows, eq_norm_hint_rows, eq_norm_words, hint_eq_clauses,
};
use crate::{ProviderKind, VtScreen};

/// A clipped page can request a redraw but has no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupScreen {
    Clipped,
    Ready(StartupPage),
}

/// The control with focus, including the state of the data sharing box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupPage {
    Theme,
    SharingOff,
    Previous,
    Done,
    SecurityNotes,
    SignedIn,
}

/// Read the client's own rows at launch. Never combine a pointer from the
/// last size with the label that occupies its position at the new size.
#[must_use]
pub fn read_startup(
    provider: ProviderKind,
    screen: &VtScreen,
    lines: &[String],
) -> Option<StartupScreen> {
    if !screen.frame_complete() || !screen.redrawn() || !screen.active_buffer_known() {
        return None;
    }
    let rows: Vec<_> = lines
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();
    // Antigravity on a VT100 and Codex with --no-alt-screen hide the
    // cursor while drawing their menus on the primary screen.
    let menu = screen.alternate() || screen.cursor_hidden();
    match provider {
        ProviderKind::Antigravity if menu => antigravity(&rows, screen),
        ProviderKind::ClaudeCode => claude(&rows, screen.cols()),
        ProviderKind::Codex if menu => codex(&rows, screen),
        _ => None,
    }
}

fn skip_logo<'a>(mut rows: &'a [&'a str]) -> &'a [&'a str] {
    while let [first, rest @ ..] = rows
        && first.chars().all(|c| " ▄▀█▓▒░.*".contains(c))
    {
        rows = rest;
    }
    rows
}

/// A meter such as "▅ 60%(4d)" can follow the effort. An agent's
/// notification or another request must not disappear with it.
fn setup_meter(text: &str) -> bool {
    let Some((bar, value)) = text.split_once(' ') else {
        return false;
    };
    let Some((percent, reset)) = value.strip_suffix(')').and_then(|s| s.split_once("%(")) else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    matches!(bar, "▁" | "▂" | "▃" | "▄" | "▅" | "▆" | "▇" | "█")
        && digits(percent)
        && percent.parse::<u8>().is_ok_and(|p| p <= 100)
        && reset.strip_suffix(['m', 'h', 'd']).is_some_and(digits)
}

/// Consume the entire footer. Effort can be part of a model name or
/// follow it in a separate field, but it cannot occur twice.
fn setup_model(row: &str) -> bool {
    let row = match row.split_once(" · ") {
        Some(("auto" | "plan" | "accept-edits", rest)) => rest,
        _ => row,
    };
    let row = match row.rsplit_once(" · ") {
        Some((head, tail)) if setup_meter(tail) => head,
        _ => row,
    };
    let model = match row.split_once(" · ") {
        Some((model, "low" | "medium" | "high" | "xhigh")) => model,
        Some(_) => return false,
        None => match row.split_once(" (") {
            Some((model, "Low)" | "Medium)" | "High)" | "XHigh)")) => model,
            _ => row,
        },
    };
    matches!(
        model,
        "Gemini 3.8 Flash"
            | "Gemini 4 Carbon"
            | "Gemini 4 Hydrogen"
            | "Gemini 4 Neon"
            | "Claude Opus 5.5"
            | "Claude Opus 5.6"
            | "Claude Sonnet 5.5"
            | "GPT-OSS 120B"
    )
}

fn antigravity(rows: &[&str], screen: &VtScreen) -> Option<StartupScreen> {
    use StartupPage::*;
    const WELCOME: &str = "Welcome to Antigravity CLI!";
    const TERMS: &str = "Terms of Service & Data Use";
    const SCROLL: &str = "shift+↑/↓ scroll";
    let mut rows = skip_logo(rows);
    if let [rest @ .., last] = rows
        && setup_model(last)
    {
        rows = rest;
    }
    // A short pane can lose the title. In a narrow one even the buttons
    // can be cut short. The privacy links are cropped without a scroll
    // hint. Only a new, complete frame can authorize a key.
    let title = *rows.first()?;
    let welcome = title.len() >= 7 && WELCOME.starts_with(title);
    let terms = title.len() >= 7 && TERMS.starts_with(title);
    let button = rows.iter().any(|r| {
        r.contains("[Done]")
            || r.contains("[Previous]")
            || r.len() >= 4 && ("[Next]".starts_with(*r) || "[Previous]".starts_with(*r))
    });
    let scroll = rows
        .iter()
        .any(|r| ends_with_ci(r, SCROLL) || r.starts_with("shift+") && SCROLL.starts_with(*r));
    if button
        && (scroll && (welcome || terms || screen.rows() <= 8)
            || welcome
                && rows
                    .iter()
                    .any(|r| r.starts_with("(widen") && !r.ends_with(')'))
            || terms && screen.cols() < "https://policies.google.com/privacy".len())
    {
        return Some(StartupScreen::Clipped);
    }
    let [body @ .., buttons, keys] = rows else {
        return None;
    };
    let confirm = hint_eq_clauses(keys, &["↑/↓ navigate", "enter confirm"]);
    let toggle = hint_eq_clauses(keys, &["↑/↓ navigate", "enter toggle"]);
    if let [WELCOME, choices @ ..] = body
        && *buttons == "[Next]"
        && confirm
    {
        return agy_theme(choices).then_some(StartupScreen::Ready(Theme));
    }
    let [TERMS, text @ ..] = body else {
        return None;
    };
    let page = if toggle && eq_norm_words(buttons, "[Previous] [Done]") {
        SharingOff
    } else if confirm && eq_norm_words(buttons, "> Previous [Done]") {
        Previous
    } else if confirm && eq_norm_words(buttons, "[Previous] > Done") {
        Done
    } else {
        return None;
    };
    // This version has one optional checkbox. A changed disclosure, a
    // second choice, or a checked box must stay with the person.
    let rule = text
        .iter()
        .position(|r| r.starts_with("----") && r.chars().all(|c| c == '-'))?;
    if !eq_norm_compact_rows(
        &text[..rule],
        "\
        AI coding agents are known to have certain security risks, including autonomous code \
        execution, data exfiltration, prompt injection and supply chain risks. \
        Ensure that you monitor and verify all actions taken by the agent.",
    ) {
        return None;
    }
    let (first, rest) = text[rule + 1..].split_first()?;
    let first = if toggle {
        first.strip_prefix('>')?.trim_start()
    } else {
        *first
    };
    let label = first.strip_prefix("[ ] ")?;
    let copy = "\
        Yes, I agree to help improve Antigravity CLI by allowing Google to collect and use my \
        Interactions data, subject to the Google Antigravity CLI Terms of Service and Google \
        Privacy Policy. I understand I can choose to opt out later whenever I want via my settings. \
        Links: - Terms of Service: https://antigravity.google/terms \
        - Privacy Policy: https://policies.google.com/privacy";
    let copy = copy.strip_prefix(label)?;
    eq_norm_compact_rows(rest, copy).then_some(StartupScreen::Ready(page))
}

/// Every option is present and exactly one has the client's selection mark.
fn marked_theme<'a>(choices: impl Iterator<Item = &'a str>, names: &[&str], mark: &str) -> bool {
    let mut selected = false;
    let all = choices
        .map(|choice| {
            if !selected && let Some(name) = choice.strip_prefix(mark) {
                selected = true;
                name
            } else {
                choice
            }
        })
        .eq(names.iter().copied());
    all && selected
}

/// Read the choices to the left of the preview. Its sample commands,
/// warnings, and key hints are decoration.
fn agy_theme(rows: &[&str]) -> bool {
    const TITLE: &str = "Choose your color scheme:";
    const THEMES: [&str; 8] = [
        "terminal",
        "light",
        "solarized light",
        "colorblind-friendly light",
        "dark",
        "solarized dark",
        "colorblind-friendly dark",
        "tokyo night",
    ];
    let [title, body @ .., end] = rows else {
        return false;
    };
    if *title == TITLE {
        return *end == "(widen the terminal to see a preview)"
            && marked_theme(body.iter().copied(), &THEMES, "> ");
    }
    if !title
        .strip_prefix(TITLE)
        .is_some_and(|r| r.trim().starts_with("╭─") && r.ends_with('╮'))
        || !end.starts_with("╰─")
        || !end.ends_with('╯')
    {
        return false;
    }
    let mut choices = Vec::new();
    for row in body {
        let Some((choice, _)) = row.strip_suffix('│').and_then(|r| r.split_once('│')) else {
            return false;
        };
        if !choice.trim().is_empty() {
            choices.push(choice.trim());
        }
    }
    marked_theme(choices.into_iter(), &THEMES, "> ")
}

const CLAUDE_NOTES: &str = "\
    Security notes: 1. Claude can make mistakes. You're responsible for Claude's actions and \
    should always review them, especially when running code. \
    2. Due to prompt injection risks, only use it with code you trust \
    Learn more: https://code.claude.com/docs/en/security Press Enter to continue";

fn claude_version(word: &str) -> bool {
    word.strip_prefix('v').is_some_and(|v| {
        v.split('.').count() == 3
            && v.split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

// The welcome line can wrap between any two words, including before the
// version. Nothing else may follow the version on its row.
fn claude_welcome<'a>(rows: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let mut title = "Welcome to Claude Code".split_whitespace();
    for (i, row) in rows.iter().enumerate() {
        let mut words = row.split_whitespace();
        while let Some(word) = words.next() {
            match title.next() {
                Some(expected) if word == expected => {}
                None if claude_version(word) && words.next().is_none() => {
                    return Some(&rows[i + 1..]);
                }
                _ => return None,
            }
        }
    }
    None
}

fn claude(rows: &[&str], cols: usize) -> Option<StartupScreen> {
    const HINTS: [&str; 4] = [
        "↑/↓ to navigate · enter to continue · ctrl+t to disable highlighting",
        "↑/↓ to navigate · enter to continue · ctrl+t to enable highlighting",
        "enter to continue · ctrl+t to disable highlighting",
        "enter to continue · ctrl+t to enable highlighting",
    ];
    let body = claude_welcome(rows);
    let rows = body.map(skip_logo).unwrap_or(rows);
    let notes = match rows {
        [version, rest @ ..] if body.is_none() && claude_version(version) => Some(rest),
        _ => body.map(|_| rows),
    };
    if let Some(notes) = notes {
        if eq_norm_compact_rows(notes, CLAUDE_NOTES) {
            return Some(if body.is_some() {
                StartupScreen::Ready(StartupPage::SecurityNotes)
            } else {
                StartupScreen::Clipped
            });
        }
        // The number and text wrap in separate columns. At ten columns
        // the period after each number lands below the first word.
        if cols <= 10 && notes.starts_with(&["Security", "notes:"]) {
            let split = CLAUDE_NOTES
                .replace("1. Claude", "1 Claude.")
                .replace("2. Due to", "2 Due to.");
            if eq_norm_compact_rows(notes, &split) {
                return Some(StartupScreen::Clipped);
            }
        }
    }
    // A short pane can lose the title or the rule above the keys. Check
    // the entire visible suffix. The Enter hint alone occurs at sign-in too.
    if body.is_none() {
        let suffix = |full: &str, required: &str| {
            let Some(first) = rows.first().and_then(|row| row.split_whitespace().next()) else {
                return false;
            };
            full.match_indices(first).any(|(i, _)| {
                let tail = &full[i..];
                tail.contains(required) && eq_norm_hint_rows(rows, tail)
            })
        };
        if suffix(CLAUDE_NOTES, "/docs/en/security")
            || HINTS[..2].iter().any(|hint| suffix(hint, "ctrl+t"))
        {
            return Some(StartupScreen::Clipped);
        }
    }
    let rule = |row: &&str| row.starts_with("╌╌╌") && row.chars().all(|c| c == '╌');
    let end = rows.iter().rposition(rule)?;
    let keys = &rows[end + 1..];
    if !HINTS.iter().any(|hint| eq_norm_hint_rows(keys, hint)) {
        return None;
    }
    // Below 40 columns Claude repeats + and - on continuation lines in
    // the sample. Even when every label fits, read it again at full width.
    if body.is_none() || cols < 40 {
        return Some(StartupScreen::Clipped);
    }
    let start = rows.iter().position(rule)?;
    let ["Let's get started.", menu @ ..] = &rows[..start] else {
        return None;
    };
    // A saved selection can scroll the first option out of view.
    if menu
        .iter()
        .any(|t| t.ends_with('…') || (t.starts_with(['↑', '↓']) && t.ends_with(" more")))
    {
        return Some(StartupScreen::Clipped);
    }
    let choice = menu
        .iter()
        .position(|r| r.ends_with("Auto (match terminal)"))?;
    if !eq_norm_compact_rows(
        &menu[..choice],
        "\
        Choose the text style that looks best with your terminal To change this later, run /theme",
    ) {
        return None;
    }
    let themes = &menu[choice..];
    let known = [
        "Auto (match terminal)",
        "Dark mode",
        "Light mode",
        "Dark mode (colorblind-friendly)",
        "Light mode (colorblind-friendly)",
        "Dark mode (ANSI colors only)",
        "Light mode (ANSI colors only)",
    ];
    let example = r#"1 function greet() {
        2 - console.log("Hello, World!");
        2 + console.log("Hello, Claude!");
        3 }"#;
    (start < end
        && eq_norm_compact_rows(&rows[start + 1..end], example)
        && marked_theme(themes.iter().copied(), &known, "❯ ✔ "))
    .then_some(StartupScreen::Ready(StartupPage::Theme))
}

fn codex(rows: &[&str], screen: &VtScreen) -> Option<StartupScreen> {
    // Only the receipt for a subscription login. The provider picker,
    // the API billing receipt, and model offers also end in an Enter hint.
    const RECEIPT: &str = "\
        Welcome to Codex, OpenAI's command-line coding agent \
        ✓ Signed in with your ChatGPT account You're in control \
        Learn about permissions and approvals in the Codex docs \
        Codex can make mistakes Review the code it writes and commands it runs \
        Included with your ChatGPT plan Your plan's rate limits and training data preferences apply \
        Press enter to continue";
    // Codex 0.180 reserves a 60 by 21 stage for its Braille animation
    // only when the pane reaches 64 by 41. Ignore only those cells.
    let mut rows = skip_logo(rows);
    if screen.cols() >= 64 && screen.rows() >= 41 {
        for _ in 0..21 {
            let [first, rest @ ..] = rows else { break };
            if first.chars().count() > 60
                || !first
                    .chars()
                    .all(|c| matches!(c, ' ' | '\u{2801}'..='\u{28ff}'))
            {
                break;
            }
            rows = rest;
        }
    }
    if eq_norm_compact_rows(rows, RECEIPT) {
        return Some(StartupScreen::Ready(StartupPage::SignedIn));
    }
    // Codex draws from the top down. In a very short pane even the
    // sign-in line can be off screen. The title can request a redraw,
    // never a key, since the sign-in picker shares it.
    // The account wraps onto another line when "ChatGPT account" does
    // not fit. In a smaller grid the title itself can end mid-word.
    let title_only =
        screen.cursor_hidden() && (screen.rows() <= 8 || screen.cols() < "ChatGPT account".len());
    let partial_title = screen.rows().saturating_mul(screen.cols()) < "  Welcome to Codex,".len();
    let signed_in = rows.iter().any(|r| r.starts_with('✓'));
    let last = rows.last()?.split_whitespace().next_back()?;
    RECEIPT
        .match_indices(last)
        .any(|(i, _)| {
            let prefix = &RECEIPT[..i + last.len()];
            (title_only && (partial_title || prefix.contains("Welcome to Codex"))
                || signed_in && prefix.contains("your ChatGPT account"))
                && eq_norm_compact_rows(rows, prefix)
        })
        .then_some(StartupScreen::Clipped)
}
